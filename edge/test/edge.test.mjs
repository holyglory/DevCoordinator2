// Edge behavior against a fixture OIDC issuer, a fake daemon socket, and
// real upstream servers. Run: node --test edge/test
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import crypto from 'node:crypto';
import { channel } from 'node:diagnostics_channel';
import { once } from 'node:events';
import fs from 'node:fs/promises';
import http from 'node:http';
import https from 'node:https';
import net from 'node:net';
import os from 'node:os';
import path from 'node:path';
import { after, before, test } from 'node:test';
import tls from 'node:tls';

import {
  createEdge,
  trustedLoopbackAgent,
  trustedLoopbackConsole,
  loadConfig,
  LOCAL_AGENT_HEADER,
  LOCAL_AGENT_HEADER_VALUE,
} from '../devcoordinator2-edge.mjs';
import { canonicalJson } from '../lib/routes-store.mjs';
import { createProxy } from '../lib/proxy.mjs';
import { startIssuer } from './fixture-issuer.mjs';
import { createPageLocalization } from '../lib/localization.mjs';

const BASE = 'example.test';
const CONSOLE_DOCUMENT = '<!doctype html><title>Prepared Console fixture</title>';
let tmp; let issuer; let upstream; let upstreamPort; let daemonSock; let daemon; let daemonCalls = []; let edge; let port; let pendingWaitHooks; let edgeConfig;

function document(routes, access, generation) {
  routes = routes.map(route => ({...route, lease_id: route.lease_id || 'l' + route.deployment_id + route.component}));
  const payload = { generation, published_at: '2026-01-01T00:00:00Z', domain: BASE, routes, access };
  const sha = crypto.createHash('sha256').update(canonicalJson(payload)).digest('hex');
  return JSON.stringify({ schema: 2, payload_sha256: sha, ...payload });
}

async function publish(routes, access, generation) {
  const file = path.join(tmp, 'routes.json');
  await fs.writeFile(`${file}.tmp`, document(routes, access, generation));
  await fs.rename(`${file}.tmp`, file);
  await edge.store.reload();
}

function get(pathname, { host, cookie, acceptLanguage, authorization, method = 'GET', body, targetPort = port } = {}) {
  return new Promise((resolve, reject) => {
    const req = http.request({ host: '127.0.0.1', port: targetPort, path: pathname, method,
      headers: { host: host || `console.${BASE}`, ...(cookie ? { cookie } : {}),
        ...(acceptLanguage ? { 'accept-language': acceptLanguage } : {}),
        ...(authorization ? { authorization } : {}),
        ...(body ? { 'content-type': 'application/json' } : {}) } }, (res) => {
      const chunks = [];
      res.on('data', (c) => chunks.push(c));
      res.on('end', () => resolve({ status: res.statusCode, headers: res.headers, body: Buffer.concat(chunks).toString() }));
    });
    req.on('error', reject);
    if (body) req.write(JSON.stringify(body));
    req.end();
  });
}

function cookieOf(res, name) {
  const raw = [].concat(res.headers['set-cookie'] || []).find((c) => c.startsWith(`${name}=`));
  return raw ? raw.split(';')[0] : null;
}

async function signIn(returnTo = '/') {
  const start = await get(`/auth/start?${new URLSearchParams({ rt: returnTo })}`);
  assert.equal(start.status, 302);
  const flow = cookieOf(start, 'dc_flow');
  const authorize = await fetch(start.headers.location, { redirect: 'manual' });
  assert.equal(authorize.status, 302);
  const callback = new URL(authorize.headers.get('location'));
  assert.equal(callback.origin, edge.consoleOrigin);
  const done = await get(`${callback.pathname}${callback.search}`, { cookie: flow });
  assert.equal(done.status, 302, done.body);
  assert.equal(done.headers.location, returnTo);
  return done;
}

before(async () => {
  tmp = await fs.mkdtemp(path.join(os.tmpdir(), 'dc2-edge-'));
  issuer = await startIssuer({ claims: { email: 'dev@example.test', sub: 'sub-dev' } });
  upstream = http.createServer((req, res) => {
    res.writeHead(200, { 'content-type': 'application/json' });
    res.end(JSON.stringify({ host: req.headers.host, path: req.url, forwarded: req.headers['x-forwarded-host'] || null, cookie: req.headers.cookie || null, who: req.headers['x-devcoordinator2-email'] || null, route: req.headers['x-devcoordinator2-route-id'] || null, agent: req.headers[LOCAL_AGENT_HEADER] || null }));
  });
  await new Promise((r) => upstream.listen(0, '127.0.0.1', r));
  upstreamPort = upstream.address().port;
  daemonSock = path.join(tmp, 'daemon.sock');
  daemon = net.createServer((socket) => {
    let buf = '';
    socket.on('data', (c) => { buf += c; if (buf.endsWith('\n')) {
      const req = JSON.parse(buf); daemonCalls.push(req);
      assert.equal(req.protocol, 3);
      assert.deepEqual(Object.keys(req).sort(), ['client', 'id', 'operation', 'params', 'protocol']);
      if (req.operation === 'event.wait' && pendingWaitHooks) {
        socket.once('close', pendingWaitHooks.closed);
        pendingWaitHooks.received();
        return;
      }
      if (req.params.project_id === 'lost-reply') {
        // A parser may quote invalid response bytes in its diagnostic.
        socket.end(['project.checkout.remove.start', 'project.job.status'].includes(req.operation) ? 'private-diagnostic\n' : '');
        return;
      }
      socket.end(`${JSON.stringify({ protocol: 3, id: req.id, ok: true, data: { echoed: req.operation, identity: req.client.identity, params: req.params } })}\n`);
    } });
  });
  await new Promise((r) => daemon.listen(daemonSock, r));
  const consoleDir = path.join(tmp, 'console');
  await fs.mkdir(consoleDir);
  await fs.writeFile(path.join(consoleDir, 'index.html'), CONSOLE_DOCUMENT);
  edgeConfig = { baseDomain: BASE, consoleHost: `console.${BASE}`, httpPort: 0, httpOnly: true,
    sessionSecret: 'test-secret-at-least-16-bytes', oidcIssuer: issuer.url, oidcClientId: 'test-client',
    oidcClientSecret: 'test-secret', routesFile: path.join(tmp, 'routes.json'), stateDir: path.join(tmp, 'edge-state'),
    daemonSocket: daemonSock, consoleDir, uiSourceRevision: 'git:edge-static-fixture' };
  edge = await createEdge(edgeConfig, { log: { info() {}, warn() {}, error: (...a) => console.error('EDGE', ...a), debug() {} } });
  [port] = await edge.listen();
});

after(async () => {
  try {
    await edge?.close();
    await issuer?.close();
    upstream?.closeAllConnections?.();
    for (const server of [upstream, daemon]) {
      if (server?.listening) await new Promise((resolve) => server.close(resolve));
    }
  } finally {
    if (tmp) await fs.rm(tmp, { recursive: true, force: true });
  }
});

function certificate(dir, host) {
  const tlsCert = path.join(dir, 'test.crt');
  const tlsKey = path.join(dir, 'test.key');
  execFileSync('openssl', ['req', '-x509', '-newkey', 'ec', '-pkeyopt', 'ec_paramgen_curve:prime256v1',
    '-nodes', '-days', '1', '-subj', `/CN=${host}`, '-addext', `subjectAltName=DNS:${host}`,
    '-keyout', tlsKey, '-out', tlsCert], { stdio: 'ignore' });
  return { tlsCert, tlsKey };
}

for (const secure of [false, true]) {
  test(`an idle ${secure ? 'HTTPS' : 'HTTP'} upstream can expire without losing or replaying requests`, { timeout: 10000 }, async (t) => {
    const host = `app.${BASE}`;
    const requests = [];
    let partial;
    const tlsFiles = secure && certificate(await fs.mkdtemp(path.join(tmp, 'upstream-')), host);
    const app = tlsFiles
      ? https.createServer({ cert: await fs.readFile(tlsFiles.tlsCert), key: await fs.readFile(tlsFiles.tlsKey) })
      : http.createServer();
    app.on('request', async (req, res) => {
      let body = '';
      for await (const chunk of req) body += chunk;
      requests.push([req.method, req.url, body]);
      if (req.url === '/reset') return req.socket.destroy();
      if (req.url === '/partial') {
        partial = res;
        res.writeHead(200, { 'content-length': 100 });
        return res.write('prefix');
      }
      res.end(req.headers['x-devcoordinator2-email']);
    });
    const proxy = createProxy({
      sessionCookieName: 'dc2_session', log: { warn() {}, error: assert.fail },
      renderBadGateway: (req, res) => res.writeHead(502).end(),
    });
    const gateway = http.createServer((req, res) => {
      // The peer has expired this socket, but the proxy cannot observe the FIN
      // until the next event-loop turn. No timer or scheduling race is needed.
      if (req.url === '/save') app.closeIdleConnections();
      proxy.forward(req, res, {
        port: app.address().port, publicHost: host, route: { auth: 'authenticated' },
        localAttribution: { routeId: 'isolated/app', email: 'dev@example.test' },
        upstreamScheme: secure ? 'https' : 'http', upstreamServerName: host,
        upstreamTlsVerify: false, // disposable self-signed upstream only
      });
    });
    t.after(async () => {
      proxy.close();
      await Promise.all([gateway, app].map(server => new Promise(resolve => {
        server.close(resolve);
        server.closeAllConnections();
      })));
    });
    app.listen(0, '127.0.0.1');
    gateway.listen(0, '127.0.0.1');
    await Promise.all([once(app, 'listening'), once(gateway, 'listening')]);
    // A retry after a stale write might reach the application only once.
    // Count the proxy's own attempts as well as the requests it delivered.
    const starts = channel('http.client.request.start');
    const appHost = `127.0.0.1:${app.address().port}`;
    const attempts = [];
    const observe = ({ request }) => {
      if (request.getHeader('host') === appHost) attempts.push(request.path);
    };
    starts.subscribe(observe);
    t.after(() => starts.unsubscribe(observe));
    const targetPort = gateway.address().port;
    const post = { host, targetPort, method: 'POST', body: { value: 1 } };
    const warm = await get('/warm', { host, targetPort });
    const saved = await get('/save', post);
    const reset = await get('/reset', post);
    const stream = http.get({ host: '127.0.0.1', port: targetPort, path: '/partial' });
    const [response] = await once(stream, 'response');
    const [prefix] = await once(response, 'data');
    const aborted = once(response, 'aborted', { signal: AbortSignal.timeout(5000) });
    partial.destroy();
    await aborted;
    const recovered = await get('/after', { host, targetPort });

    assert.deepEqual([warm.status, saved.status, reset.status, response.statusCode, recovered.status], [200, 200, 502, 200, 200]);
    assert.equal(saved.body, 'dev@example.test');
    assert.equal(prefix.toString(), 'prefix');
    assert.equal(response.complete, false);
    assert.deepEqual(requests, [
      ['GET', '/warm', ''], ['POST', '/save', '{"value":1}'], ['POST', '/reset', '{"value":1}'],
      ['GET', '/partial', ''], ['GET', '/after', ''],
    ]);
    assert.deepEqual(attempts, requests.map(([, url]) => url));
  });

  test(`stopping the ${secure ? 'HTTPS' : 'HTTP'} edge closes idle, pending and refused upgrades`, async () => {
    const dir = await fs.mkdtemp(path.join(tmp, 'shutdown-'));
    const config = { ...edgeConfig, httpOnly: !secure, httpsPort: 0,
      routesFile: path.join(dir, 'routes.json'), stateDir: path.join(dir, 'state') };
    const host = `open.${BASE}`;
    await fs.writeFile(config.routesFile, document([
      { deployment_id: 'd0123456789abcd02', component: 'api', label: 'open', domain: host,
        port: upstreamPort, scheme: 'http', auth: 'public', generation: 1 },
    ], { owners: [], grants: [] }, 1));
    if (secure) Object.assign(config, certificate(dir, host));
    const local = await createEdge(config, { log: { info() {}, warn() {}, error() {}, debug() {} } });
    const sockets = [];
    function track(socket) {
      sockets.push(socket);
      socket.on('error', () => {}); // an interrupted handshake can reset on shutdown
      return socket;
    }
    let timer;
    try {
      const [bound] = await local.listen();
      const address = { host: '127.0.0.1', port: bound };
      const options = { signal: AbortSignal.timeout(5000) };
      if (secure) {
        // A connected client that never sends ClientHello has no HTTP request.
        const stalled = track(net.connect(address));
        await once(stalled, 'connect', options);
        stalled.resume();
      }
      for (const kind of ['open', 'pending', 'refused']) {
        const client = track(secure
          ? tls.connect({ ...address, servername: host, ca: await fs.readFile(config.tlsCert) })
          : net.connect(address));
        await once(client, secure ? 'secureConnect' : 'connect', options);
        const received = once(upstream, 'upgrade', options);
        const key = crypto.randomBytes(16).toString('base64');
        client.write(`GET /${kind} HTTP/1.1\r\nHost: ${host}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n`
          + `Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: ${key}\r\n\r\n`);
        const [request, peer] = await received;
        track(peer);
        assert.equal(request.url, `/${kind}`);
        peer.on('end', () => peer.end());
        peer.resume();
        client.resume();
        if (kind === 'pending') continue;
        const response = once(client, 'data', options);
        if (kind === 'refused') {
          peer.write('HTTP/1.1 403 Forbidden\r\nContent-Length: 100\r\n\r\npartial');
          assert.match(String((await response)[0]), /^HTTP\/1\.1 403/);
          continue;
        }
        const accept = crypto.createHash('sha1').update(key + '258EAFA5-E914-47DA-95CA-C5AB0DC85B11').digest('base64');
        peer.write('HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n'
          + `Sec-WebSocket-Accept: ${accept}\r\n\r\n`);
        assert.match(String((await response)[0]), /^HTTP\/1\.1 101/);
        // A working tunnel survives idle time while other handshakes start.
        const ping = once(client, 'data', options);
        peer.write(Buffer.from([0x89, 0]));
        assert.deepEqual((await ping)[0], Buffer.from([0x89, 0]));
        const pong = once(peer, 'data', options);
        const frame = Buffer.from([0x8a, 0x80, 1, 2, 3, 4]);
        client.write(frame);
        assert.deepEqual((await pong)[0], frame);
      }
      assert.ok(sockets.every(socket => !socket.destroyed));
      const closed = sockets.map(socket => new Promise(resolve => socket.once('close', resolve)));
      await Promise.race([
        Promise.all([local.close(), local.close(), ...closed]),
        new Promise((_, reject) => {
          timer = setTimeout(() => reject(new Error('edge shutdown left a connection open')), 2000);
        }),
      ]);
    } finally {
      clearTimeout(timer);
      for (const socket of sockets) socket.destroy();
      await local.close();
      await fs.rm(dir, { recursive: true, force: true });
    }
  });
}

test('sign-in pages use each enabled language, script preferences and validated locale cookies', async () => {
  const manifest=JSON.parse(await fs.readFile(new URL('../../console/locales/manifest.json',import.meta.url),'utf8'));
  for(const entry of manifest.locales.filter(entry=>entry.status==='enabled')) {
    const reply=await get('/auth/login',{acceptLanguage:entry.tag});
    const messages=Object.assign({},...await Promise.all(entry.files.auth.map(file=>fs.readFile(new URL('../../console/locales/'+file,import.meta.url),'utf8').then(JSON.parse))));
    assert.equal(reply.status,200);
    assert.ok(reply.body.includes(`lang="${entry.tag}"`),entry.tag);
    assert.ok(reply.body.includes(messages.googleSignIn),entry.tag);
  }
  for(const [options,expected] of [
    [{acceptLanguage:'zh-HK,uk-UA;q=0.8'},'zh-Hant'],
    [{acceptLanguage:'zh-SG'},'zh-Hans'],
    [{acceptLanguage:'uk-UA',cookie:'dc2-locale=ja'},'ja'],
    [{acceptLanguage:'uk-UA',cookie:'dc2-locale=../../invalid'},'uk'],
    [{acceptLanguage:'xx-XX'},'en'],
  ]) assert.ok((await get('/auth/login',options)).body.includes(`lang="${expected}"`),expected);
});

test('missing edge catalog fragments preserve the selected locale and English plural grammar', async () => {
  const catalogDir=await fs.mkdtemp(path.join(tmp,'locale-fault-'));
  const manifest=JSON.parse(await fs.readFile(new URL('../../console/locales/manifest.json',import.meta.url),'utf8'));
  const source=manifest.locales.find(entry=>entry.tag===manifest.sourceLocale);
  for(const file of source.files.auth) {
    await fs.mkdir(path.dirname(path.join(catalogDir,file)),{recursive:true});
    await fs.copyFile(new URL('../../console/locales/'+file,import.meta.url),path.join(catalogDir,file));
  }
  await fs.writeFile(path.join(catalogDir,'manifest.json'),JSON.stringify({sourceLocale:manifest.sourceLocale,locales:[
    {...source,status:'enabled',files:{auth:source.files.auth}},
    {tag:'fr',status:'enabled',direction:'ltr',files:{auth:['fr/missing.json']}},
  ]}));
  const pages=createPageLocalization(catalogDir);
  const request=pages.forRequest({headers:{'accept-language':'fr'}});
  assert.equal(request.locale,'fr');
  assert.equal(request.t('retrySeconds',{count:0}),'You can try again in about 0 seconds.');
  assert.equal(request.t('retrySeconds',{count:1}),'You can try again in about 1 second.');
  assert.equal(request.t('googleSignIn'),'Sign in with Google');
});

test('public route proxies directly and protected deployment returns from Console sign-in', async () => {
  await publish([
    { deployment_id: 'd0123456789abcd01', component: 'api', label: 'app', domain: `app.${BASE}`, port: upstreamPort, scheme: 'http', auth: 'authenticated', generation: 1 },
    { deployment_id: 'd0123456789abcd02', component: 'api', label: 'open', domain: `open.${BASE}`, port: upstreamPort, scheme: 'http', auth: 'public', generation: 1 },
  ], { owners: ['owner@example.test'], grants: [{ identity: 'dev@example.test', deployment_id: 'd0123456789abcd01', role: 'access' }] }, 1);
  const open = await get('/x?y=1', { host: `open.${BASE}` });
  assert.equal(open.status, 200);
  assert.equal(JSON.parse(open.body).path, '/x?y=1');
  const path = '/project/a%20b?view=rtl&path=src%2Ftop.sv&tag=a+b&tag=b';
  const destination = `http://app.${BASE}:${port}${path}`;
  const closed = await get(path, { host: `app.${BASE}:${port}` });
  assert.equal(closed.status, 302);
  const login = new URL(closed.headers.location, destination);
  const page = await get(login.pathname + login.search, { host: login.host });
  assert.equal(page.status, 200, 'A signed-out browser must reach the form in one redirect');
  assert.equal(login.origin, edge.consoleOrigin);
  assert.equal(login.pathname, '/auth/login');
  assert.equal(login.searchParams.get('rt'), destination);
  assert.match(page.body, /<form method="get" action="\/auth\/start">/);
  const field = page.body.match(/<input type="hidden" name="rt" value="([^"]+)">/);
  assert.ok(field, 'The form carries the deployment return address');
  const returnTo = field[1].replaceAll('&amp;', '&');
  assert.equal(returnTo, destination);
  const done = await signIn(returnTo);
  const back = new URL(done.headers.location);
  const reply = await get(back.pathname + back.search, { host: back.host, cookie: cookieOf(done, 'dc2_session') });
  assert.equal(reply.status, 200);
  assert.equal(JSON.parse(reply.body).path, path);
  assert.equal(JSON.parse(reply.body).who, 'dev@example.test');
  const alternatePort = port === 8080 ? 8888 : 8080;
  const otherHost = await get('/', { host: `app.${BASE}:${alternatePort}` });
  assert.equal(new URL(otherHost.headers.location).searchParams.get('rt'), `http://app.${BASE}:${port}/`);
  const missing = await get('/', { host: `nope.${BASE}` });
  assert.equal(missing.status, 404);
  assert.ok(missing.body.includes(`<code>nope.${BASE}</code>`));
  assert.ok(!missing.body.includes(`nope.${BASE}.${BASE}`));
});

test('sign-in admits the invited identity via the daemon and enforces grants per request', async () => {
  const anonymousConsole = await get('/');
  assert.equal(anonymousConsole.status, 302);
  assert.ok(!anonymousConsole.body.includes(CONSOLE_DOCUMENT));
  const session = cookieOf(await signIn(), 'dc2_session');
  assert.ok(session, 'session cookie issued');
  const consoleDocument = await get('/', { cookie: session });
  assert.equal(consoleDocument.status, 200);
  assert.equal(consoleDocument.body, CONSOLE_DOCUMENT);
  assert.equal(consoleDocument.headers['x-ui-source-revision'], 'git:edge-static-fixture');
  const accept = daemonCalls.find((c) => c.operation === 'user.accept_invitation');
  assert.equal(accept.protocol, 3);
  assert.equal(accept.client.identity, 'dev@example.test');
  assert.equal(accept.client.kind, 'edge');
  const ok = await get('/hello', { host: `app.${BASE}`, cookie: session });
  assert.equal(ok.status, 200, ok.body);
  const seen = JSON.parse(ok.body);
  assert.equal(seen.forwarded, `app.${BASE}`);
  assert.match(seen.host, /^127\.0\.0\.1:\d+$/,
    'upstream Host is the loopback target so dev servers need no allowedHosts');
  assert.equal(seen.cookie, null, 'session cookie never reaches the upstream');
  assert.equal(seen.who, 'dev@example.test', 'upstream learns the verified identity');
  assert.equal(seen.route, 'd0123456789abcd01/api');
  assert.equal(JSON.parse((await get('/x', { host: `open.${BASE}` })).body).who, null, 'public routes carry no identity');
  // Revocation: republish without the grant -> denied on the next request.
  await publish(edge.store.current().routes, { owners: ['owner@example.test'], grants: [] }, 2);
  const denied = await get('/hello', { host: `app.${BASE}`, cookie: session });
  assert.equal(denied.status, 403);
  // Owners pass everywhere.
  await publish(edge.store.current().routes, { owners: ['dev@example.test'], grants: [] }, 3);
  assert.equal((await get('/hello', { host: `app.${BASE}`, cookie: session })).status, 200);
  // Console API bridge carries the identity to the daemon; unauthenticated is 401.
  const api = await get('/api/v3/deployment.list', { cookie: session, method: 'POST', body: {} });
  assert.equal(api.status, 200);
  assert.equal(JSON.parse(api.body).data.identity, 'dev@example.test');
  const capacity = await get('/api/v3/test.capacity.get', {
    cookie: session, method: 'POST', body: {},
  });
  assert.equal(capacity.status, 200);
  assert.equal(JSON.parse(capacity.body).data.echoed, 'test.capacity.get');
  assert.ok(daemonCalls.some((c) => c.operation === 'test.capacity.get'));
  for (const [operation, body] of [
    ['agent.hub.console.rooms', { space: 'private', limit: 1 }],
    ['agent.hub.console.file', { space: 'private', room_id: 'room', file_id: 'file', offset: 0 }],
  ]) {
    const response = await get(`/api/v3/${operation}`, { cookie: session, method: 'POST', body });
    assert.equal(response.status, 200);
    assert.equal(JSON.parse(response.body).data.echoed, operation);
    assert.ok(daemonCalls.some((call) => call.operation === operation
      && call.client.identity === 'dev@example.test'));
    assert.equal((await get(`/api/v3/${operation}`, { method: 'POST', body })).status, 401);
  }
  const logCatalog = await get('/api/v3/test.log.catalog', {
    cookie: session, method: 'POST', body: { path: '/repo', run_id: 't-run' },
  });
  assert.equal(logCatalog.status, 200);
  assert.equal(JSON.parse(logCatalog.body).data.echoed, 'test.log.catalog');
  const failureContext = await get('/api/v3/test.log.failure_context', {
    cookie: session, method: 'POST', body: { path: '/repo', check: 'unit' },
  });
  assert.equal(failureContext.status, 200);
  assert.equal(JSON.parse(failureContext.body).data.echoed,
    'test.log.failure_context');
  assert.ok(daemonCalls.some((c) => c.operation === 'test.log.catalog'
    && c.client.identity === 'dev@example.test'));
  assert.equal((await get('/api/v3/deployment.list', { method: 'POST', body: {} })).status, 401);
  const malformed = await get('/api/v3/project.job.status', {
    cookie: session, method: 'POST', body: { project_id: 'lost-reply', job_id: 'job' },
  });
  assert.equal(malformed.status, 503);
  assert.deepEqual(JSON.parse(malformed.body).error, {
    code: 'daemon_unavailable', message: 'invalid protocol-v3 daemon JSON',
  });
  for (const action of ['start', 'job', 'cancel']) {
    const operation = `project.checkout.remove.${action}`;
    const body = action === 'start'
      ? { project_id: 'lost-reply', plan_id: 'plan', fingerprint: 'private-print', idempotency_key: 'private-key' }
      : { project_id: 'lost-reply', job_id: 'job' };
    const count = daemonCalls.length;
    const response = await get(`/api/v3/${operation}`, { cookie: session, method: 'POST', body });
    assert.equal(daemonCalls.length, count + 1);
    assert.equal(response.status, 503);
    const { error } = JSON.parse(response.body);
    assert.equal(error.code, 'daemon_unavailable');
    assert.match(error.message, /project\.checkout\.remove\.job/);
    if (action === 'start') assert.match(error.message, /storage\.history without an artifact filter/);
    assert.doesNotMatch(response.body, /private-|example\.test|lost-reply/);
  }
  // ping is the daemon's one dotless operation and passes; other dotless words
  // are grammar garbage and never reach the daemon.
  const ping = await get('/api/v3/ping', { cookie: session, method: 'POST', body: {} });
  assert.equal(ping.status, 200);
  assert.ok(daemonCalls.some((c) => c.operation === 'ping'));
  assert.equal((await get('/api/v3/bogus', { cookie: session, method: 'POST' })).status, 400);
  assert.ok(!daemonCalls.some((c) => c.operation === 'bogus'));
  assert.equal((await get('/api/v3/test..get', { cookie: session, method: 'POST' })).status, 400);
  const legacy = await get('/api/deployment.list', { cookie: session, method: 'POST', body: {} });
  assert.equal(legacy.status, 400);
  assert.equal(JSON.parse(legacy.body).protocol, 3);
  assert.equal(JSON.parse(legacy.body).error.code, 'protocol_unsupported');
});

test('dedicated agent hub endpoint enforces its action allowlist and bearer forwarding', async () => {
  const invalid = await get('/.well-known/devcoordinator2/agent-hub', { method: 'POST', body: { action: { kind: 'daemon_passthrough', operation: 'ping' } } });
  assert.equal(invalid.status, 400);
  assert.equal(daemonCalls.some((call) => call.operation === 'agent.hub.remote' && call.params?.action?.kind === 'daemon_passthrough'), false);
  const publicRegister = await get('/.well-known/devcoordinator2/agent-hub', { method: 'POST', body: { action: { kind: 'register', space: 'public', display_name: 'Public agent' } } });
  assert.equal(publicRegister.status, 200);
  const first = daemonCalls.at(-1);
  assert.equal(first.operation, 'agent.hub.remote');
  assert.equal(first.client.identity, undefined);
  assert.equal(first.params.action.kind, 'register');
  assert.equal(first.params.bearer, undefined);
  const privateDirectory = await get('/.well-known/devcoordinator2/agent-hub', { method: 'POST', authorization: 'Bearer current-key', body: { action: { kind: 'directory', space: 'private', limit: 10 } } });
  assert.equal(privateDirectory.status, 200);
  const second = daemonCalls.at(-1);
  assert.equal(second.params.bearer, 'current-key');
  assert.equal(second.params.action.kind, 'directory');
  for (const kind of ['console_rooms', 'console_file']) {
    const response = await get('/.well-known/devcoordinator2/agent-hub', {
      method: 'POST', body: { action: { kind, space: 'private' } },
    });
    assert.equal(response.status, 400);
    assert.equal(daemonCalls.some((call) => call.operation === 'agent.hub.remote'
      && call.params?.action?.kind === kind), false);
  }
  const malformedAuth = await get('/.well-known/devcoordinator2/agent-hub', { method: 'POST', authorization: 'Basic nope', body: { action: { kind: 'directory', space: 'public' } } });
  assert.equal(malformedAuth.status, 400);
});

test('malformed, stale, or tampered route documents never clear served routes', async () => {
  const before = edge.store.current();
  const file = path.join(tmp, 'routes.json');
  await fs.writeFile(file, '{"schema": 1, "gen');
  await edge.store.reload();
  assert.equal(edge.store.current().generation, before.generation);
  const tampered = JSON.parse(document(before.routes, before.access, before.generation + 1));
  tampered.routes[0].port = 1;
  await fs.writeFile(file, JSON.stringify(tampered));
  await edge.store.reload();
  assert.equal(edge.store.current().routes[0].port, before.routes[0].port);
  await fs.writeFile(file, document(before.routes, before.access, 0));
  await edge.store.reload();
  assert.equal(edge.store.current().generation, before.generation);
  // Last-known-good copy exists for daemon-restart continuity.
  const lkg = JSON.parse(await fs.readFile(path.join(tmp, 'edge-state', 'routes.last-known-good.json'), 'utf8'));
  assert.equal(lkg.generation, before.generation);
  assert.equal((await get('/healthz')).status, 200);
});

test('disconnecting a Console event wait closes the daemon subscription', async () => {
  const session = cookieOf(await signIn(), 'dc2_session');
  let receivedResolve; let closedResolve;
  const received = new Promise((resolve) => { receivedResolve = resolve; });
  const closed = new Promise((resolve) => { closedResolve = resolve; });
  pendingWaitHooks = { received: receivedResolve, closed: closedResolve };
  const request = http.request({
    host: '127.0.0.1', port, path: '/api/v3/event.wait', method: 'POST',
    headers: { host: `console.${BASE}`, cookie: session, 'content-type': 'application/json' },
  });
  request.on('error', () => {});
  request.end(JSON.stringify({ filters: [{ filter_id: 'health', categories: ['health'] }] }));
  await Promise.race([
    received,
    new Promise((_, reject) => setTimeout(() => reject(new Error('daemon wait was not received')), 1000)),
  ]);
  request.destroy();
  await Promise.race([
    closed,
    new Promise((_, reject) => setTimeout(() => reject(new Error('daemon wait socket stayed open')), 1000)),
  ]);
  pendingWaitHooks = null;
});

test('trusted Console access uses a direct loopback peer and never a forwarded identity', async () => {
  const origin = `http://console.${BASE}`;
  const request = (remoteAddress, headers = {}) => ({ socket: { remoteAddress }, headers });
  for (const address of ['127.0.0.1', '127.0.0.2', '::1', '::ffff:127.0.0.1']) {
    assert.equal(trustedLoopbackConsole(request(address), origin, true), true);
    assert.equal(trustedLoopbackConsole(request(address), origin, false), false);
    assert.equal(trustedLoopbackConsole(request(address, { origin }), origin, true), true);
    for (const headers of [{ 'x-forwarded-for': '127.0.0.1' }, { forwarded: 'for=127.0.0.1' },
      { origin: 'http://untrusted.example' }, { 'sec-fetch-site': 'cross-site' }]) {
      assert.equal(trustedLoopbackConsole(request(address, headers), origin, true), false);
    }
  }
  for (const peer of ['192.0.2.1', '10.0.0.2', '::ffff:192.0.2.1', '::ffff:127.not.an.ip', '']) {
    assert.equal(trustedLoopbackConsole(request(peer, { 'x-forwarded-for': '127.0.0.1' }), origin, true), false);
  }
  assert.equal(loadConfig({ EDGE_BASE_DOMAIN: BASE }).trustLocalConsole, false);
  assert.equal(loadConfig({ EDGE_BASE_DOMAIN: BASE, EDGE_TRUST_LOCAL_CONSOLE: '1' }).trustLocalConsole, true);
  await publish([{ deployment_id: 'd0123456789abcd01', component: 'api', label: 'app', domain: `app.${BASE}`, port: upstreamPort, scheme: 'http', auth: 'authenticated', generation: 1 }], { owners: ['owner@example.test'], grants: [] }, 30);
  const localEdge = await createEdge({ ...edgeConfig, trustLocalConsole: true, stateDir: path.join(tmp, 'local-edge') },
    { log: { info() {}, warn() {}, error() {}, debug() {} } });
  const [localPort] = await localEdge.listen();
  const call = (pathname, { method = 'GET', headers = {}, body } = {}) => new Promise((resolve, reject) => {
    const req = http.request({ hostname: '127.0.0.1', port: localPort, path: pathname,
      method, headers: { host: `console.${BASE}`, ...headers } }, response => {
      const chunks = [];
      response.on('data', chunk => chunks.push(chunk));
      response.on('end', () => resolve({ status: response.statusCode, text: Buffer.concat(chunks).toString() }));
    });
    req.on('error', reject);
    req.end(body);
  });
  try {
    const consoleDocument = await call('/');
    assert.equal(consoleDocument.status, 200);
    assert.equal(consoleDocument.text, CONSOLE_DOCUMENT);
    const before = daemonCalls.length;
    const local = await call('/api/v3/user.whoami', { method: 'POST', body: '{}' });
    assert.equal(local.status, 200);
    assert.equal(daemonCalls.length, before + 1);
    assert.equal(daemonCalls.at(-1).client.identity, undefined);
    assert.equal((await call('/api/v3/user.whoami', { method: 'POST', body: '{}', headers: { origin: 'http://untrusted.example' } })).status, 401);
    assert.equal((await call('/', { headers: { forwarded: 'for=127.0.0.1' } })).status, 302);
    assert.equal((await call('/', { headers: { host: `app.${BASE}` } })).status, 302);
  } finally {
    await localEdge.close();
  }
});

test('trusted local agent marker bypasses deployment auth only on direct loopback', async () => {
  const origin = `http://app.${BASE}`;
  const request = (remoteAddress, headers = {}) => ({ socket: { remoteAddress }, headers });
  const marker = { [LOCAL_AGENT_HEADER]: LOCAL_AGENT_HEADER_VALUE };
  for (const address of ['127.0.0.1', '127.0.0.2', '::1', '::ffff:127.0.0.1']) {
    assert.equal(trustedLoopbackAgent(request(address, marker), origin, true), true);
    assert.equal(trustedLoopbackAgent(request(address, marker), origin, false), false);
    assert.equal(trustedLoopbackAgent(request(address, { [LOCAL_AGENT_HEADER]: 'wrong' }), origin, true), false);
    assert.equal(trustedLoopbackAgent(request(address), origin, true), false);
    assert.equal(trustedLoopbackAgent(request(address, { ...marker, 'x-forwarded-for': '127.0.0.1' }), origin, true), false);
    assert.equal(trustedLoopbackAgent(request(address, { ...marker, origin: 'http://untrusted.example' }), origin, true), false);
    assert.equal(trustedLoopbackAgent(request(address, { ...marker, 'sec-fetch-site': 'cross-site' }), origin, true), false);
  }
  for (const peer of ['192.0.2.1', '10.0.0.2', '::ffff:192.0.2.1', '']) {
    assert.equal(trustedLoopbackAgent(request(peer, marker), origin, true), false);
  }
  assert.equal(loadConfig({ EDGE_BASE_DOMAIN: BASE }).trustLocalAgent, false);
  assert.equal(loadConfig({ EDGE_BASE_DOMAIN: BASE, EDGE_TRUST_LOCAL_AGENT: '1' }).trustLocalAgent, true);

  await publish([
    { deployment_id: 'd0123456789abcd01', component: 'api', label: 'app', domain: `app.${BASE}`, port: upstreamPort, scheme: 'http', auth: 'authenticated', generation: 40 },
  ], { owners: ['owner@example.test'], grants: [] }, 40);
  const localEdge = await createEdge({ ...edgeConfig, trustLocalAgent: true, stateDir: path.join(tmp, 'agent-edge') },
    { log: { info() {}, warn() {}, error() {}, debug() {} } });
  const [localPort] = await localEdge.listen();
  const call = (headers = {}) => new Promise((resolve, reject) => {
    const req = http.request({ hostname: '127.0.0.1', port: localPort, path: '/agent-check',
      headers: { host: `app.${BASE}`, ...headers } }, response => {
      const chunks = [];
      response.on('data', chunk => chunks.push(chunk));
      response.on('end', () => resolve({ status: response.statusCode, headers: response.headers, body: Buffer.concat(chunks).toString() }));
    });
    req.on('error', reject);
    req.end();
  });
  try {
    const accepted = await call(marker);
    assert.equal(accepted.status, 200, accepted.body);
    const seen = JSON.parse(accepted.body);
    assert.equal(seen.who, null, 'agent access does not fabricate a public identity');
    assert.equal(seen.route, 'd0123456789abcd01/api');
    assert.equal(seen.cookie, null, 'edge session cookies remain private');
    assert.equal(seen.agent, null, 'the agent marker never reaches the deployment');
    assert.equal((await call()).status, 302, 'the marker is required');
    assert.equal((await call({ ...marker, 'x-forwarded-for': '127.0.0.1' })).status, 302,
      'forwarded requests stay behind sign-in');
    assert.equal((await call({ ...marker, origin: 'http://untrusted.example' })).status, 302,
      'cross-origin browser requests stay behind sign-in');
    assert.equal((await call({ ...marker, [LOCAL_AGENT_HEADER]: 'wrong' })).status, 302,
      'the marker value is exact');
  } finally {
    await localEdge.close();
  }
});
