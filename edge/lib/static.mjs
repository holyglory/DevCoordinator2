// Static UI file server for the DevOps Console control panel.
// Console files require revalidation. A prepared body never grants read access.

import { createHash } from 'node:crypto';
import { createReadStream, constants as fsConstants } from 'node:fs';
import { access, lstat, open, stat } from 'node:fs/promises';
import path from 'node:path';
import { pipeline } from 'node:stream/promises';
import { promisify } from 'node:util';
import { brotliCompress, gzip, createBrotliCompress, createGzip, constants as zlibConstants } from 'node:zlib';

const MIME = new Map([
  ['.html', 'text/html; charset=utf-8'],
  ['.css', 'text/css; charset=utf-8'],
  ['.js', 'text/javascript; charset=utf-8'],
  ['.mjs', 'text/javascript; charset=utf-8'],
  ['.svg', 'image/svg+xml'],
  ['.woff2', 'font/woff2'],
  ['.ttf', 'font/ttf'],
  ['.pfb', 'application/octet-stream'],
  ['.bcmap', 'application/octet-stream'],
  ['.wasm', 'application/wasm'],
  ['.png', 'image/png'],
  ['.ico', 'image/x-icon'],
  ['.json', 'application/json; charset=utf-8'],
  ['.txt', 'text/plain; charset=utf-8'],
]);

const COMPRESSIBLE = new Set(['.html', '.css', '.js', '.mjs', '.svg', '.json', '.txt']);
const MIN_COMPRESSION_BYTES = 1024;
const MAX_PREPARED_INDEX_BYTES = 64 * 1024;
// Only the root-level static dependencies of index.html and bootstrap.mjs.
// No request-defined keys, query strings, catalogs or nested files are retained.
const SHELL_ASSETS = new Set([
  'app.js', 'theme.js', 'bootstrap.mjs', 'i18n.mjs', 'i18n-core.mjs', 'navigation.js',
  'glossary.js', 'artifact-content.js', 'artifacts.js', 'tests.js', 'workspace.js',
  'usage-loading.js', 'performance.js', 'health.js', 'tickets.js', 'sketches.js', 'servers.js',
  'storage.js', 'project-explorer.js', 'project-shell.js',
  'app.css', 'design-system.css', 'glossary.css', 'artifacts.css', 'tests.css',
  'workspace.css', 'i18n.css', 'tickets.css', 'agent-hub.css', 'sketches.css', 'servers.css',
  'storage.css', 'project-explorer.css', 'health.css', 'performance.css',
]);
const MAX_SHELL_SOURCE_BYTES = 512 * 1024;
const MAX_VARIANT_BYTES = 128 * 1024;
const MAX_PREPARATIONS = 6;
const READ_FLAGS = fsConstants.O_RDONLY | fsConstants.O_NOFOLLOW | fsConstants.O_NONBLOCK;
const STATS = { bigint: true };
const compressBrotli = promisify(brotliCompress);
const compressGzip = promisify(gzip);

function sameDirectory(a, b) {
  return a.dev === b.dev && a.ino === b.ino;
}

function sameFile(a, b) {
  return a.dev === b.dev && a.ino === b.ino && a.size === b.size
    && a.mtimeNs === b.mtimeNs && a.ctimeNs === b.ctimeNs
    && a.mode === b.mode && a.uid === b.uid && a.gid === b.gid;
}

async function readStable(file, before) {
  const buffer = Buffer.alloc(Number(before.size) + 1);
  let length = 0;
  while (length < buffer.length) {
    const { bytesRead } = await file.read(buffer, length, buffer.length - length, length);
    if (!bytesRead) break;
    length += bytesRead;
  }
  if (length !== Number(before.size) || !sameFile(before, await file.stat(STATS))) return null;
  return buffer.subarray(0, length);
}

function compress(body, encoding) {
  return encoding === 'br'
    ? compressBrotli(body, { params: { [zlibConstants.BROTLI_PARAM_QUALITY]: 5 } })
    : compressGzip(body, { level: 6 });
}

function acceptedEncoding(header) {
  const choices = new Map();
  for (const part of String(header || '').toLowerCase().split(',')) {
    const [name, ...params] = part.trim().split(';');
    if (!name) continue;
    const q = params.map((item) => item.trim()).find((item) => item.startsWith('q='));
    const quality = q ? Number(q.slice(2)) : 1;
    choices.set(name, Number.isFinite(quality) ? quality : 0);
  }
  const permits = (name) => (choices.get(name) ?? choices.get('*') ?? 0) > 0;
  if (permits('br')) return 'br';
  if (permits('gzip')) return 'gzip';
  return null;
}

export function createStaticServer({ dir, log, sourceRevision = '' } = {}) {
  if (!dir) throw new TypeError('createStaticServer: dir is required');
  const root = path.resolve(dir);
  const index = path.join(root, 'index.html');
  let preparedIndex = null;
  let preparation;
  const shellVariants = new Map();
  let preparing = 0;

  // Only the small entry document is prepared before the first navigation.
  function prepare() {
    return preparation ??= (async () => {
      let file;
      try {
        const directory = await stat(root, STATS);
        file = await open(index, READ_FLAGS);
        const before = await file.stat(STATS);
        if (!before.isFile() || before.size > MAX_PREPARED_INDEX_BYTES) return;
        const body = await readStable(file, before);
        if (!body) return;
        const variants = { identity: body };
        if (body.length >= MIN_COMPRESSION_BYTES) {
          [variants.br, variants.gzip] = await Promise.all([
            compress(body, 'br'), compress(body, 'gzip'),
          ]);
        }
        if (Object.values(variants).reduce((total, value) => total + value.length, 0) > 3 * MAX_PREPARED_INDEX_BYTES) return;
        preparedIndex = { directory, file: before, variants };
      } catch (error) {
        if (!['ENOENT', 'ENOTDIR', 'ELOOP'].includes(error.code)) throw error;
      } finally {
        await file?.close();
      }
    })();
  }

  // At most two 128 KiB variants per fixed filename. Readers share compression
  // job, but each reader checks its own opened file and directory. A superseded
  // job can never invalidate or populate the new entry.
  function shellVariant(base, encoding, file, before, directory) {
    const key = base + ':' + encoding;
    const prior = shellVariants.get(key);
    if (prior && sameFile(before, prior.file) && sameDirectory(directory, prior.directory)) {
      return prior.body;
    }
    shellVariants.delete(key);
    if (before.size > MAX_SHELL_SOURCE_BYTES || preparing >= MAX_PREPARATIONS) return null;
    const entry = { file: before, directory };
    shellVariants.set(key, entry);
    preparing++;
    entry.body = (async () => {
      try {
        const source = await readStable(file, before);
        if (!source) return null;
        const encoded = await compress(source, encoding);
        if (encoded.length <= MAX_VARIANT_BYTES) entry.body = Buffer.from(encoded);
        return encoded;
      } finally {
        preparing--;
        if (!Buffer.isBuffer(entry.body) && shellVariants.get(key) === entry) shellVariants.delete(key);
      }
    })();
    return entry.body;
  }

  function sendText(res, status, body, extraHeaders = {}) {
    const buf = Buffer.from(body, 'utf8');
    if (res.headersSent) {
      res.destroy();
      return;
    }
    res.writeHead(status, {
      'content-type': 'text/plain; charset=utf-8',
      'content-length': buf.length,
      'x-content-type-options': 'nosniff',
      'cache-control': 'no-store',
      ...extraHeaders,
    });
    res.end(buf);
  }

  async function handle(req, res) {
    try {
      const method = req.method || 'GET';
      if (method !== 'GET' && method !== 'HEAD') {
        sendText(res, 405, 'method not allowed', { allow: 'GET, HEAD' });
        return;
      }

      let pathname;
      try {
        pathname = decodeURIComponent(new URL(req.url || '/', 'http://localhost').pathname);
      } catch {
        sendText(res, 400, 'bad request');
        return;
      }
      if (pathname.includes('\0')) {
        sendText(res, 400, 'bad request');
        return;
      }
      if (pathname === '/') pathname = '/index.html';

      // Traversal guard: resolve relative to the root and require the result
      // to stay under it. The leading '.' keeps absolute-looking paths inside.
      const abs = path.resolve(root, '.' + pathname);
      if (abs !== root && !abs.startsWith(root + path.sep)) {
        sendText(res, 404, 'not found');
        return;
      }

      const base = path.basename(abs);
      const ext = path.extname(base).toLowerCase();
      // Only the known asset types are ever served; dotfiles never are.
      if (base.startsWith('.') || !MIME.has(ext)) {
        sendText(res, 404, 'not found');
        return;
      }

      for (let attempt = 0; attempt < 3; attempt++) {
        // Opening the exact source checks current ACLs even on a conditional
        // request. Stream from that same descriptor if no variant is reused.
        const file = abs === index ? null : await open(abs, READ_FLAGS);
        try {
          if (await serve(req, res, abs, base, ext, file) !== false) return;
        } finally {
          await file?.close();
        }
      }
      sendText(res, 503, 'source changed');
    } catch (err) {
      if (['ENOENT', 'ENOTDIR', 'EACCES', 'EPERM', 'ELOOP', 'ENXIO'].includes(err.code)) {
        sendText(res, 404, 'not found');
        return;
      }
      log?.error?.('static handler failure', { error: err?.message });
      if (!res.headersSent) sendText(res, 500, 'internal error');
      else res.destroy();
    }
  }

  // Return false to reopen a source that changed during an asynchronous read.
  async function serve(req, res, abs, base, ext, file) {
    const preferred = COMPRESSIBLE.has(ext) ? acceptedEncoding(req.headers['accept-encoding']) : null;
    const shell = preferred && path.dirname(abs) === root && SHELL_ASSETS.has(base);
    // Another navigation can invalidate the prepared entry while these
    // independent lookups are in flight. Validate the same entry we saw.
    const candidate = abs === index ? preparedIndex : null;
    let st, directory;
    if (shell) {
      let current;
      [st, directory, current] = await Promise.all([
        file.stat(STATS), stat(root, STATS), lstat(abs, STATS),
      ]);
      if (!sameFile(st, current)) return false;
    } else if (abs === index) {
      [st, directory] = await Promise.all([
        lstat(abs, STATS), stat(root, STATS), access(abs, fsConstants.R_OK),
      ]);
    } else {
      st = await file.stat(STATS);
    }
    if (!st.isFile()) {
      sendText(res, 404, 'not found');
      return;
    }

    let prepared = null;
    if (candidate && candidate === preparedIndex) {
      if (sameFile(st, candidate.file) && sameDirectory(directory, candidate.directory)) {
        prepared = candidate;
      } else {
        preparedIndex = null;
      }
    }

    const encoding = st.size >= MIN_COMPRESSION_BYTES ? preferred : null;
    const encodingTag = encoding ? `-${encoding}` : '';
    // A same-size edit or atomic replacement can preserve mtime. Keep the
    // validator opaque and bind it to the full source and representation.
    const identity = createHash('sha256').update([
      sourceRevision, st.dev, st.ino, st.size,
      st.mtimeNs, st.ctimeNs, st.mode, st.uid, st.gid,
    ].join(':')).digest('base64url');
    const etag = `"${identity}${encodingTag}"`;
    const headers = {
      'content-type': MIME.get(ext),
      etag,
      'cache-control': 'no-cache',
      'x-content-type-options': 'nosniff',
    };
    if (sourceRevision) headers['x-ui-source-revision'] = sourceRevision;
    if (COMPRESSIBLE.has(ext)) headers.vary = 'Accept-Encoding';
    if (encoding) headers['content-encoding'] = encoding;

    const inm = req.headers['if-none-match'];
    if (inm && inm.split(',').some((t) => {
      const tag = t.trim();
      return tag === etag || tag === 'W/' + etag;
    })) {
      res.writeHead(304, headers);
      res.end();
      return;
    }

    if (!encoding) headers['content-length'] = String(st.size);
    if (req.method === 'HEAD') {
      res.writeHead(200, headers);
      res.end();
      return;
    }

    let body = prepared?.variants[encoding || 'identity'];
    if (shell && encoding) {
      body = shellVariant(base, encoding, file, st, directory);
      if (body && !Buffer.isBuffer(body)) {
        body = await body;
        if (!body) return false;
        const [current, parent] = await Promise.all([lstat(abs, STATS), stat(root, STATS)]);
        if (!sameFile(st, current) || !sameDirectory(directory, parent)) return false;
      }
    }
    res.writeHead(200, headers);
    if (body) {
      res.end(body);
      return;
    }
    const stream = file ? file.createReadStream({ autoClose: false }) : createReadStream(abs, { flags: READ_FLAGS });
    if (encoding === 'br') {
      await pipeline(stream, createBrotliCompress({
        params: { [zlibConstants.BROTLI_PARAM_QUALITY]: 5 },
      }), res);
    } else if (encoding === 'gzip') {
      await pipeline(stream, createGzip({ level: 6 }), res);
    } else {
      await pipeline(stream, res);
    }
  }

  return { handle, prepare };
}
