import assert from 'node:assert/strict';
import { createHook } from 'node:async_hooks';
import { execFileSync } from 'node:child_process';
import { renameSync } from 'node:fs';
import fs from 'node:fs/promises';
import http from 'node:http';
import os from 'node:os';
import path from 'node:path';
import { test } from 'node:test';
import { brotliDecompressSync, gunzipSync } from 'node:zlib';
import { createStaticServer } from '../lib/static.mjs';

// Read the actual wire bytes so client-side decompression doesn't contribute
// to the count of server compression jobs.
function rawGet(url, agent, encoding, extra = {}) {
  return new Promise((resolve, reject) => {
    const request = http.get(url, { agent, headers: { 'accept-encoding': encoding, ...extra } }, response => {
      const chunks = [];
      response.on('data', chunk => chunks.push(chunk));
      response.on('error', reject);
      response.on('end', () => resolve({
        status: response.statusCode, headers: response.headers, body: Buffer.concat(chunks),
      }));
    });
    request.on('error', reject);
    request.setTimeout(5000, () => request.destroy(new Error('static request did not settle')));
  });
}

async function observeCompression(run, onFirstJob) {
  let jobs = 0;
  const hook = createHook({ init(_, type) {
    if (type === 'ZLIB' && ++jobs === 1) onFirstJob?.();
  } });
  hook.enable();
  try { return { result: await run(), jobs }; }
  finally { hook.disable(); }
}

test('unversioned Console assets revalidate and reload changed source', async () => {
  const directory = await fs.mkdtemp(path.join(os.tmpdir(), 'dc2-static-refresh-'));
  await fs.writeFile(path.join(directory, 'app.js'), 'old source');
  await fs.writeFile(path.join(directory, 'font.woff2'), Buffer.from('wOF2'));
  const document = '<!doctype html><title>Console</title>' + '<p>Entry document</p>'.repeat(100);
  await fs.writeFile(path.join(directory, 'index.html'), document);
  const assets = createStaticServer({ dir: directory });
  await assets.prepare();
  const server = http.createServer((request, response) => assets.handle(request, response));
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  const origin = `http://127.0.0.1:${server.address().port}`;
  try {
    let indexTag;
    for (const [accept, encoding] of [['identity', null], ['gzip', 'gzip'], ['br', 'br'], ['br;q=0,gzip', 'gzip'], ['*;q=0', null]]) {
      const headers = { 'accept-encoding': accept };
      const index = await fetch(`${origin}/`, { headers });
      assert.equal(index.status, 200);
      assert.equal(index.headers.get('content-encoding'), encoding);
      assert.equal(index.headers.get('vary'), 'Accept-Encoding');
      assert.equal(index.headers.get('cache-control'), 'no-cache');
      assert.equal(await index.text(), document);
      indexTag = index.headers.get('etag');
      const head = await fetch(`${origin}/index.html`, { method: 'HEAD', headers });
      assert.equal(head.status, 200);
      assert.equal(head.headers.get('etag'), indexTag);
      assert.equal(await head.text(), '');
      assert.equal(head.headers.get('content-length'), encoding ? null : String(Buffer.byteLength(document)));
      const conditional = await fetch(`${origin}/index.html`, { headers: { ...headers, 'if-none-match': `"other", W/${indexTag}` } });
      assert.equal(conditional.status, 304);
      assert.equal(await conditional.text(), '');
    }
    const replacement = document + '<p>New source</p>';
    await fs.writeFile(path.join(directory, 'index.html'), replacement);
    const replaced = await fetch(`${origin}/`, { headers: { 'if-none-match': indexTag, 'accept-encoding': 'br' } });
    assert.equal(replaced.status, 200);
    assert.equal(await replaced.text(), replacement);
    assert.notEqual(replaced.headers.get('etag'), indexTag);
    const first = await fetch(`${origin}/app.js?v=shared-theme-20260905`);
    assert.equal(first.headers.get('cache-control'), 'no-cache');
    assert.equal(await first.text(), 'old source');
    const etag = first.headers.get('etag');
    const unchanged = await fetch(`${origin}/app.js`, { headers: { 'if-none-match': etag } });
    assert.equal(unchanged.status, 304);
    await fs.writeFile(path.join(directory, 'app.js'), 'updated Console source');
    const changed = await fetch(`${origin}/app.js`, { headers: { 'if-none-match': etag } });
    assert.equal(changed.status, 200);
    assert.equal(await changed.text(), 'updated Console source');
    assert.notEqual(changed.headers.get('etag'), etag);
    const font = await fetch(`${origin}/font.woff2`);
    assert.equal(font.status, 200);
    assert.equal(font.headers.get('content-type'), 'font/woff2');
    assert.equal(font.headers.get('x-content-type-options'), 'nosniff');
    const indexFile = path.join(directory, 'index.html');
    const fixedTime = new Date('2026-01-01T00:00:00Z');
    for (const mutation of ['overwrite', 'atomic replacement']) {
      const original = '<!doctype html><p>' + 'A'.repeat(2048) + '</p>';
      const changed = original.replaceAll('A', 'B');
      await fs.writeFile(indexFile, original);
      await fs.utimes(indexFile, fixedTime, fixedTime);
      const fresh = createStaticServer({ dir: directory });
      await fresh.prepare();
      server.removeAllListeners('request');
      server.on('request', (request, response) => fresh.handle(request, response));
      // Reuse a group of live connections so several navigation requests
      // revalidate the same prepared entry after the file changes.
      const readEntries = (headers = {}) => Promise.all(Array.from({ length: 24 }, async (_, i) => {
        const response = await fetch(i % 2 ? `${origin}/` : `${origin}/index.html`, { headers });
        return { status: response.status, text: await response.text(), etag: response.headers.get('etag') };
      }));
      const warm = await readEntries();
      for (const entry of warm) {
        assert.equal(entry.status, 200);
        assert.equal(entry.text, original);
      }
      const before = await fs.stat(indexFile);
      if (mutation === 'overwrite') {
        await fs.writeFile(indexFile, changed);
        await fs.utimes(indexFile, fixedTime, fixedTime);
      } else {
        const next = path.join(directory, 'next-index.html');
        await fs.writeFile(next, changed);
        await fs.utimes(next, fixedTime, fixedTime);
        await fs.rename(next, indexFile);
      }
      const after = await fs.stat(indexFile);
      assert.equal(after.size, before.size, mutation);
      assert.equal(after.mtimeMs, before.mtimeMs, mutation);
      if (mutation === 'overwrite') {
        assert.equal(after.ino, before.ino);
        assert.notEqual(after.ctimeMs, before.ctimeMs);
      } else {
        assert.notEqual(after.ino, before.ino);
      }
      for (const entry of await readEntries({ 'if-none-match': warm[0].etag })) {
        assert.equal(entry.status, 200, mutation);
        assert.notEqual(entry.etag, warm[0].etag, mutation);
        assert.equal(entry.text, changed, mutation);
      }
    }
  } finally {
    server.closeAllConnections();
    await new Promise((resolve) => server.close(resolve));
    await fs.rm(directory, { recursive: true, force: true });
  }
});

test('cold Console requests share compressed script and style bytes across connections and query strings', async () => {
  const directory = await fs.mkdtemp(path.join(os.tmpdir(), 'dc2-static-compressed-'));
  const assets = createStaticServer({ dir: directory, sourceRevision: 'git:source-a' });
  const server = http.createServer(assets.handle);
  const agent = new http.Agent({ keepAlive: true, maxSockets: 24 });
  const original = '/*original*/'.repeat(1400);
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  const origin = `http://127.0.0.1:${server.address().port}`;
  try {
    for (const name of ['app.js', 'app.css', 'i18n.mjs']) {
      await fs.writeFile(path.join(directory, name), original);
      const tags = new Set();
      for (const encoding of ['br', 'gzip']) {
        const url = `${origin}/${name}`;
        const head = await fetch(url, { method: 'HEAD', headers: { 'accept-encoding': encoding } });
        assert.equal(head.status, 200);
        assert.equal(head.headers.get('content-length'), null);
        const burst = () => Promise.all(Array.from({ length: 24 }, (_, i) =>
          rawGet(`${url}?version=${i}`, agent, encoding)));
        const cold = await observeCompression(burst);
        const warm = await observeCompression(burst);
        assert.equal(cold.jobs, 1, `one ${encoding} job for concurrent ${name} requests`);
        assert.equal(warm.jobs, 0, 'subsequent requests must reuse the encoded bytes');
        const decode = encoding === 'br' ? brotliDecompressSync : gunzipSync;
        const tag = cold.result[0].headers.etag;
        tags.add(tag);
        assert.equal(tag, head.headers.get('etag'));
        for (const reply of [...cold.result, ...warm.result]) {
          assert.equal(reply.status, 200);
          assert.equal(reply.headers.etag, tag);
          assert.equal(reply.headers['content-encoding'], encoding);
          assert.equal(reply.headers.vary, 'Accept-Encoding');
          assert.equal(reply.headers['cache-control'], 'no-cache');
          assert.equal(reply.headers['x-ui-source-revision'], 'git:source-a');
          assert.equal(decode(reply.body).toString(), original);
        }
        const unchanged = await rawGet(url, agent, encoding, { 'if-none-match': `"old", W/${tag}` });
        assert.equal(unchanged.status, 304);
        assert.equal(unchanged.body.length, 0);
      }
      const identity = await rawGet(`${origin}/${name}`, agent, 'br;q=0,gzip;q=0');
      assert.equal(identity.body.toString(), original);
      assert.equal(identity.headers['content-encoding'], undefined);
      tags.add(identity.headers.etag);
      assert.equal(tags.size, 3);
    }
    // Unknown files, nested bundles and oversized releases stay streamed.
    await fs.mkdir(path.join(directory, 'vendor'));
    for (const [name, text] of [
      ['other.js', original], ['vendor/app.js', original], ['app.js', 'x'.repeat(512 * 1024 + 1)],
    ]) {
      await fs.writeFile(path.join(directory, name), text);
      for (let i = 0; i < 2; i++) {
        const { result, jobs } = await observeCompression(() => rawGet(`${origin}/${name}`, agent, 'br'));
        assert.equal(jobs, 1, `${name} must stream each request`);
        assert.equal(brotliDecompressSync(result.body).toString(), text);
      }
    }
  } finally {
    agent.destroy();
    server.closeAllConnections();
    await new Promise(resolve => server.close(resolve));
    await fs.rm(directory, { recursive: true, force: true });
  }
});

test('concurrent compressed reads reject stale validators and in-flight source replacements', async () => {
  const directory = await fs.mkdtemp(path.join(os.tmpdir(), 'dc2-static-swap-'));
  const prior = directory + '-prior';
  const asset = path.join(directory, 'app.js'), next = path.join(directory, 'next');
  const fixed = new Date('2026-01-01T00:00:00Z');
  const server = http.createServer(createStaticServer({ dir: directory }).handle);
  const agent = new http.Agent({ keepAlive: true, maxSockets: 24 });
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  const url = `http://127.0.0.1:${server.address().port}/app.js`;
  const install = async (target, byte) => {
    await fs.writeFile(target, byte.repeat(32768));
    await fs.utimes(target, fixed, fixed);
  };
  const burst = tag => Promise.all(Array.from({ length: 24 }, () =>
    rawGet(url, agent, 'br', tag ? { 'if-none-match': tag } : {})));
  try {
    await install(asset, 'a');
    let tag = (await burst())[0].headers.etag;
    for (const [change, byte] of [['overwrite', 'b'], ['rename', 'c'], ['directory', 'd']]) {
      if (change === 'directory') {
        await fs.rename(directory, prior);
        await fs.mkdir(directory);
      }
      await install(change === 'rename' ? next : asset, byte);
      if (change === 'rename') await fs.rename(next, asset);
      const replies = await burst(tag);
      for (const reply of replies) {
        assert.equal(reply.status, 200, change);
        assert.equal(brotliDecompressSync(reply.body).toString(), byte.repeat(32768));
        assert.notEqual(reply.headers.etag, tag);
        assert.equal(reply.headers.etag, replies[0].headers.etag);
      }
      tag = replies[0].headers.etag;
    }
    await install(asset, 'e');
    await install(next, 'f');
    // Replace the file precisely when the real compression job begins.
    const { result } = await observeCompression(() => burst(tag), () => renameSync(next, asset));
    for (const reply of [...result, ...await burst()]) {
      assert.equal(reply.status, 200);
      assert.equal(brotliDecompressSync(reply.body).toString(), 'f'.repeat(32768));
    }
    await fs.unlink(asset);
    assert.equal((await rawGet(url, agent, 'br')).status, 404);
    await fs.symlink(path.join(prior, 'app.js'), asset);
    assert.equal((await rawGet(url, agent, 'br')).status, 404);
  } finally {
    agent.destroy();
    server.closeAllConnections();
    await new Promise(resolve => server.close(resolve));
    await fs.rm(directory, { recursive: true, force: true });
    await fs.rm(prior, { recursive: true, force: true });
  }
});

test('Console source identity is exposed when configured', async () => {
  const directory = await fs.mkdtemp(path.join(os.tmpdir(), 'dc2-static-identity-'));
  const priorDirectory = `${directory}-prior`;
  await fs.writeFile(path.join(directory, 'index.html'), '<!doctype html><title>Console</title>');
  const assets = createStaticServer({ dir: directory, sourceRevision: 'git:test-source' });
  await assets.prepare();
  const server = http.createServer((request, response) => assets.handle(request, response));
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  try {
    const response = await fetch(`http://127.0.0.1:${server.address().port}/`);
    assert.equal(response.status, 200);
    assert.equal(response.headers.get('x-ui-source-revision'), 'git:test-source');
    assert.equal(await response.text(), '<!doctype html><title>Console</title>');
    await fs.rename(directory, priorDirectory);
    await fs.mkdir(directory);
    const replacement = '<!doctype html><title>Replaced source directory</title>';
    await fs.writeFile(path.join(directory, 'index.html'), replacement);
    const changed = await fetch(`http://127.0.0.1:${server.address().port}/index.html`);
    assert.equal(changed.status, 200);
    assert.equal(changed.headers.get('x-ui-source-revision'), 'git:test-source');
    assert.equal(await changed.text(), replacement);
    await fs.unlink(path.join(directory, 'index.html'));
    const removed = await fetch(`http://127.0.0.1:${server.address().port}/`);
    assert.equal(removed.status, 404);
    const large = '<!doctype html>' + 'x'.repeat(64 * 1024);
    await fs.writeFile(path.join(directory, 'index.html'), large);
    const oversized = createStaticServer({ dir: directory });
    await oversized.prepare();
    // A fresh handler on the same real server exercises the streaming limit.
    server.removeAllListeners('request');
    server.on('request', (request, reply) => oversized.handle(request, reply));
    const streamed = await fetch(`http://127.0.0.1:${server.address().port}/`);
    assert.equal(streamed.status, 200);
    assert.equal(await streamed.text(), large);
    if (process.platform === 'linux') {
      await fs.unlink(path.join(directory, 'index.html'));
      execFileSync('mkfifo', [path.join(directory, 'index.html')], { timeout: 1000 });
      // A separate process makes a blocked FIFO open a finite test failure.
      execFileSync(process.execPath, ['--input-type=module', '--eval', `
        import assert from 'node:assert/strict';
        import http from 'node:http';
        import { createStaticServer } from ${JSON.stringify(new URL('../lib/static.mjs', import.meta.url).href)};
        const assets = createStaticServer({dir:${JSON.stringify(directory)}});
        await assets.prepare();
        const server = http.createServer((request, response) => assets.handle(request, response));
        await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
        try { assert.equal((await fetch('http://127.0.0.1:' + server.address().port)).status, 404); }
        finally { server.closeAllConnections(); await new Promise(resolve => server.close(resolve)); }
      `], { timeout: 2000, stdio: 'pipe' });
    }
  } finally {
    server.closeAllConnections();
    await new Promise((resolve) => server.close(resolve));
    await fs.rm(directory, { recursive: true, force: true });
    await fs.rm(priorDirectory, { recursive: true, force: true });
  }
});

test('prepared and streamed files require current read permission before conditional replies', async (t) => {
  if (process.getuid?.() === 0) return t.skip('root retains read authority after chmod');
  const directory = await fs.mkdtemp(path.join(os.tmpdir(), 'dc2-static-permission-'));
  const index = path.join(directory, 'index.html');
  const document = '<!doctype html><title>Permission fixture</title>';
  await fs.writeFile(index, document);
  const assets = createStaticServer({ dir: directory });
  await assets.prepare();
  const server = http.createServer((request, response) => assets.handle(request, response));
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  const origin = `http://127.0.0.1:${server.address().port}`;
  try {
    await fs.chmod(index, 0);
    const denied = await fetch(origin).catch(() => null);
    assert.ok(denied === null || denied.status >= 400, 'prepared bytes must not bypass changed permissions');
    await fs.chmod(index, 0o600);
    assert.equal(await (await fetch(origin)).text(), document);
    await fs.mkdir(path.join(directory, 'locales'));
    for (const name of ['app.js', 'locales/catalog.json']) {
      const source = path.join(directory, name);
      const text = '/* approved content */'.repeat(200);
      await fs.writeFile(source, text);
      const headers = { 'accept-encoding': 'br' };
      const url = origin + '/' + name;
      const warm = await fetch(url, { headers });
      assert.equal(await warm.text(), text);
      await fs.chmod(source, 0);
      for (const method of ['HEAD', 'GET']) {
        const blocked = await fetch(url, {
          method, headers: { ...headers, 'if-none-match': warm.headers.get('etag') },
        });
        assert.equal(blocked.status, 404, name);
        assert.ok(!(await blocked.text()).includes('approved content'));
      }
      await fs.chmod(source, 0o600);
      assert.equal(await (await fetch(url, { headers })).text(), text);
    }
  } finally {
    server.closeAllConnections();
    await new Promise((resolve) => server.close(resolve));
    await fs.rm(directory, { recursive: true, force: true });
  }
});
