// The installer fixture starts this process as its non-root caller inside the
// existing edge's private network namespace. The fixture session module is
// included by the driver. Only the private input pipe carries its synthetic key.
import http from 'node:http';
import fs from 'node:fs';
import readline from 'node:readline';
import { setTimeout as pause } from 'node:timers/promises';

const input = readline.createInterface({ input: process.stdin, terminal: false })[Symbol.asyncIterator]();
const startup = setTimeout(() => process.exit(2), 15000);
const { secret, revision, network } = JSON.parse((await input.next()).value);
if (process.getuid() === 0 || fs.readlinkSync('/proc/self/ns/net') !== network) process.exit(3);
const sessions = createSessionManager({ secret, ttlMs: 3600000, cookieName: 'dc2_session' });
const cookie = email => sessions.issue({ sub: email, email }).cookie.split(';')[0];
const viewer = 'viewer@fixture.invalid';
const accepted = cookie(viewer);
const denied = cookie('uninvited@fixture.invalid');
const domain = 'protected.fixture.invalid';
const app = http.createServer((request, response) => {
  if (request.headers['x-devcoordinator2-email'] !== viewer || request.headers.cookie) {
    response.writeHead(403).end();
    return;
  }
  response.end('protected fixture content');
});
await new Promise((resolve, reject) => {
  app.on('error', reject);
  app.listen(39127, '127.0.0.1', resolve);
});

function check(host, session, expected) {
  return new Promise((resolve, reject) => {
    const headers = session ? { host, cookie: session } : { host };
    const request = http.get({ host: '127.0.0.1', port: 8080, headers, agent: false }, response => {
      let body = '';
      response.setEncoding('utf8');
      response.on('data', chunk => { if (body.length < 64) body += chunk; });
      response.on('error', reject);
      response.on('end', () => {
        if (response.statusCode !== expected
          || (host === domain && expected === 200 && body !== 'protected fixture content')
          || (expected === 302 && !response.headers.location?.includes('/auth/login?'))
          || (host !== domain && response.headers['x-ui-source-revision'] !== revision)) {
          reject(new Error('protected route, authorization or source mismatch'));
        } else resolve();
      });
    });
    request.setTimeout(3000, () => request.destroy(new Error('edge timeout')));
    request.on('error', reject);
  });
}

let finished = false;
input.next().then(() => { finished = true; });
let samples = 0;
const start = Date.now();
let last = start;
let longestGapMs = 0;
try {
  do {
    await Promise.all([
      check(domain, accepted, 200),
      check(domain, denied, 403),
      check(domain, null, 302),
      check('console.fixture.invalid', null, 200),
    ]);
    const now = Date.now();
    longestGapMs = Math.max(longestGapMs, now - last);
    last = now;
    if (++samples === 1) {
      clearTimeout(startup);
      console.log('ready');
    }
    await pause(100);
  } while (!finished);
  console.log(JSON.stringify({ samples, elapsedMs: Date.now() - start, longestGapMs, revision,
    authorized: 200, noGrant: 403, anonymous: 302 }));
} finally {
  app.close();
  app.closeAllConnections();
}
