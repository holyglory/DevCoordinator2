import assert from 'node:assert/strict';
import { getEventListeners } from 'node:events';
import fs from 'node:fs/promises';
import net from 'node:net';
import os from 'node:os';
import path from 'node:path';
import { test } from 'node:test';

import { createDaemonClient } from '../lib/daemon-client.mjs';

async function fixture(respond, invoke, { respondOnFrame = false, connectTimeoutMs = 5000, timeoutMs = 1000 } = {}) {
  const directory = await fs.mkdtemp(path.join(os.tmpdir(), 'dc2-daemon-client-'));
  const socketPath = path.join(directory, 'daemon.sock');
  const sockets = new Set();
  const server = net.createServer({ allowHalfOpen: true }, (socket) => {
    sockets.add(socket);
    socket.on('close', () => sockets.delete(socket));
    const chunks = [];
    let responded = false;
    socket.on('data', (chunk) => {
      chunks.push(chunk);
      if (respondOnFrame && !responded && Buffer.concat(chunks).at(-1) === 0x0a) {
        responded = true;
        respond(socket, Buffer.concat(chunks));
      }
    });
    socket.on('end', () => {
      if (!responded) respond(socket, Buffer.concat(chunks));
    });
  });
  await new Promise((resolve) => server.listen(socketPath, resolve));
  try {
    return await invoke(createDaemonClient({ socketPath, connectTimeoutMs, timeoutMs }));
  } finally {
    for (const socket of sockets) socket.destroy();
    await new Promise((resolve) => server.close(resolve));
    await fs.rm(directory, { recursive: true, force: true });
  }
}

test('daemon client emits and accepts only the strict protocol-v3 envelope', async () => {
  const response = await fixture((socket, raw) => {
    assert.equal(raw.at(-1), 0x0a);
    const request = JSON.parse(raw.subarray(0, -1));
    assert.deepEqual(Object.keys(request).sort(), ['client', 'id', 'operation', 'params', 'protocol']);
    assert.equal(request.protocol, 3);
    assert.equal(request.operation, 'test.list');
    assert.deepEqual(request.params, {});
    socket.end(`${JSON.stringify({ protocol: 3, id: request.id, ok: true, data: { runs: [] } })}\n`);
  }, (client) => client.call('test.list', {}, 'owner@example.test'));
  assert.deepEqual(response.data, { runs: [] });
});

test('finite test starts are not cut off by the ordinary ten-second read lane', async () => {
  const response = await fixture((socket, raw) => {
    const request = JSON.parse(raw.subarray(0, -1));
    setTimeout(() => socket.end(`${JSON.stringify({
      protocol: 3,
      id: request.id,
      ok: true,
      data: { run_id: 'tfixture', status: 'running' },
    })}\n`), 30);
  }, (client) => client.call('test.start', {}, 'owner@example.test'), { timeoutMs: 5 });
  assert.equal(response.data.run_id, 'tfixture');
});

test('daemon client rejects old, mismatched, extra, and unframed responses', async () => {
  await assert.rejects(
    fixture((socket) => socket.end('private-diagnostic\n'), (client) => client.call('ping')),
    { message: 'invalid protocol-v3 daemon JSON' },
  );
  for (const response of [
    (id) => `${JSON.stringify({ protocol: 1, id, ok: true, result: {} })}\n`,
    () => `${JSON.stringify({ protocol: 3, id: 'wrong', ok: true, data: {} })}\n`,
    (id) => `${JSON.stringify({ protocol: 3, id, ok: true, data: {}, extra: true })}\n`,
    (id) => JSON.stringify({ protocol: 3, id, ok: true, data: {} }),
  ]) {
    await assert.rejects(
      fixture((socket, raw) => {
        const request = JSON.parse(raw.subarray(0, -1));
        socket.end(response(request.id));
      }, (client) => client.call('ping')),
      /protocol-v3|newline-terminated/,
    );
  }
});

test('daemon client enforces request and response byte caps', async () => {
  await assert.rejects(
    fixture((socket) => socket.end(Buffer.alloc(256 * 1024 + 1, 0x20)),
      (client) => client.call('ping')),
    /response exceeds 256 KiB/,
  );
  await assert.rejects(
    fixture((socket) => socket.destroy(),
      (client) => client.call('test.start', { value: 'x'.repeat(64 * 1024) })),
    /request exceeds 64 KiB/,
  );
});

test('daemon client distinguishes timeout phases and releases settled request resources', async (t) => {
  const connections = [];
  const createConnection = net.createConnection;
  t.mock.method(net, 'createConnection', (...args) => {
    const socket = createConnection(...args);
    connections.push(socket);
    return socket;
  });
  const assertReleased = (signal) => {
    const socket = connections.at(-1);
    assert.equal(socket.destroyed, true);
    assert.equal(socket.listenerCount('timeout'), 0);
    assert.equal(getEventListeners(signal, 'abort').length, 0);
  };
  const cancellation = new AbortController();
  // Only an ordinary read uses the injected response timeout.
  for (const connectTimeoutMs of [1000, 0]) {
    const connectionCount = connections.length;
    let requestAccepted = false;
    await fixture((_socket, raw) => {
      assert.equal(JSON.parse(raw.subarray(0, -1)).operation, 'ping');
      requestAccepted = true;
    }, async (client) => {
      await assert.rejects(client.call('ping', {}, null, { signal: cancellation.signal }), (error) => {
        assert.equal(requestAccepted, true);
        assert.equal(error.message, 'daemon response timeout');
        return true;
      });
      assert.equal(connections.length, connectionCount + 1);
      assertReleased(cancellation.signal);
    }, { connectTimeoutMs, timeoutMs: 50 });
  }

  await fixture(() => {}, async (client) => {
    const pending = client.call('health.summary', {}, null, { signal: cancellation.signal });
    const socket = connections.at(-1);
    assert.equal(socket.connecting, true);
    // Inject expiry before the real local handshake, which normally completes immediately.
    socket.emit('timeout');
    await assert.rejects(pending, { message: 'daemon connect timeout' });
    assertReleased(cancellation.signal);
  });

  cancellation.abort();
  await fixture(() => assert.fail('an already-cancelled request reached the daemon'), async (client) => {
    await assert.rejects(client.call('health.summary', {}, null, { signal: cancellation.signal }), { message: 'daemon request cancelled' });
    assertReleased(cancellation.signal);
  });

  const connectedCancellation = new AbortController();
  await fixture(() => {
    // Verify the extended health budget on the connected socket without
    // keeping the fixture open for the entire deadline.
    assert.equal(connections.at(-1).timeout, 20_000);
    connectedCancellation.abort();
  }, async (client) => {
    await assert.rejects(client.call('health.summary', {}, null, { signal: connectedCancellation.signal }), { message: 'daemon request cancelled' });
    assertReleased(connectedCancellation.signal);
  });
});

test('event wait remains open beyond the ordinary timeout and supports cancellation', async () => {
  const response = await fixture((socket, raw) => {
    const request = JSON.parse(raw.subarray(0, -1));
    setTimeout(() => socket.end(`${JSON.stringify({
      protocol: 3, id: request.id, ok: true,
      data: { cursor: 4, events: [], heartbeat_due: [{ filter_id: 'health', deadline_at: '2026-09-05T00:00:00Z' }] },
    })}\n`), 20);
  }, (client) => client.call('event.wait', { filters: [{ filter_id: 'health' }] }), { respondOnFrame: true, timeoutMs: 10 });
  assert.equal(response.data.heartbeat_due[0].filter_id, 'health');

  const cancellation = new AbortController();
  await assert.rejects(
    fixture(() => {}, (client) => {
      setTimeout(() => cancellation.abort(), 20);
      return client.call('event.wait', { filters: [{ filter_id: 'health' }] }, null, { signal: cancellation.signal });
    }, { respondOnFrame: true }),
    /cancelled/,
  );
  assert.equal(getEventListeners(cancellation.signal, 'abort').length, 0);
});

test('checkout receipts keep slow results and distinguish an unsent call from an unknown outcome', async (t) => {
  const createConnection = net.createConnection;
  let connection;
  t.mock.method(net, 'createConnection', (...args) => {
    connection = createConnection(...args);
    return connection;
  });
  const reference = { project_id: 'p', job_id: 'job' };
  const start = { project_id: 'p', plan_id: 'plan', fingerprint: 'private-print', idempotency_key: 'private-key' };
  for (const action of ['start', 'job', 'cancel']) {
    const operation = `project.checkout.remove.${action}`;
    const params = action === 'start' ? start : reference;
    const invoke = (client) => client.call(operation, params);
    const reply = action === 'cancel'
      ? { ok: false, error: { code: 'storage_unavailable', message: 'git_observation_unavailable', detail: '' } }
      : { ok: true, data: { targets: [{ fully_removed: true, receipt_id: 'job:item' }] } };
    const result = await fixture((socket, raw) => {
      const request = JSON.parse(raw);
      assert.equal(request.operation, operation);
      assert.deepEqual(request.params, params);
      assert.equal(connection.timeout, 100_000);
      setTimeout(() => socket.end(`${JSON.stringify({ protocol: 3, id: request.id, ...reply })}\n`), 30);
    }, invoke, { timeoutMs: 5 });
    assert.deepEqual(result.data ?? result.error, reply.data ?? reply.error);

    await assert.rejects(fixture((socket) => {
      if (action === 'cancel') socket.end();
      else connection.emit('timeout');
    }, invoke), (error) => {
      assert.match(error.message, action === 'start' ? /storage\.history/ : /project\.checkout\.remove\.job/);
      assert.doesNotMatch(error.message, /private-/);
      return true;
    });
  }
  await assert.rejects(fixture(() => assert.fail('request was not sent'), (client) => {
    const pending = client.call('project.checkout.remove.start', start);
    connection.emit('timeout');
    return pending;
  }), { message: 'daemon connect timeout' });
  const directory = await fs.mkdtemp(path.join(os.tmpdir(), 'dc2-unreachable-'));
  try {
    const client = createDaemonClient({ socketPath: path.join(directory, 'private.sock') });
    await assert.rejects(client.call('project.checkout.remove.start', start),
      { message: 'daemon connection failed before the request was sent' });
  } finally {
    await fs.rmdir(directory);
  }
});

test('deployment mutations wait for the result while ordinary reads retain their deadline', async () => {
  const delayed = (socket, raw) => {
    const request = JSON.parse(raw.subarray(0, -1));
    setTimeout(() => socket.end(`${JSON.stringify({ protocol: 3, id: request.id, ok: true, data: {} })}\n`), 40);
  };
  for (const operation of ['apply', 'rollback', 'start', 'stop', 'restart', 'remove']) {
    const result = await fixture(delayed, (client) => client.call(`deployment.${operation}`), { timeoutMs: 10 });
    assert.equal(result.ok, true);
  }
  assert.equal((await fixture(delayed, (client) => client.call('plan.recovery'), { timeoutMs: 10 })).ok, true);
  for (const operation of ['performance.overview', 'performance.review', 'review.prepare', 'completion.check']) assert.equal((await fixture(delayed, client => client.call(operation), { timeoutMs: 10 })).ok, true);
  await assert.rejects(fixture(delayed, (client) => client.call('deployment.status'), { timeoutMs: 10 }), /daemon response timeout/);
  const cancellation = new AbortController();
  await assert.rejects(fixture(delayed, (client) => {
    setTimeout(() => cancellation.abort(), 20);
    return client.call('deployment.apply', {}, null, { signal: cancellation.signal });
  }, { timeoutMs: 10 }), /cancelled/);
  assert.equal(getEventListeners(cancellation.signal, 'abort').length, 0);
});
