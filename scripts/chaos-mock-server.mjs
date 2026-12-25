// Zero-dependency loopback HTTP mock server for LeanGet chaos testing.
// Binds strictly to 127.0.0.1:0 (no external network access) and emits one
// JSON readiness line on stdout containing the ephemeral port and corpus map.

import http from "node:http";
import { Buffer } from "node:buffer";

// Precompute CRC-32 table for constructing a valid stored ZIP in memory.
const CRC_TABLE = new Uint32Array(256);
for (let i = 0; i < 256; i++) {
  let c = i;
  for (let j = 0; j < 8; j++) {
    c = (c & 1) ? (0xedb88320 ^ (c >>> 1)) : (c >>> 1);
  }
  CRC_TABLE[i] = c >>> 0;
}

function crc32(buf) {
  let c = 0xffffffff;
  for (let i = 0; i < buf.length; i++) {
    c = CRC_TABLE[(c ^ buf[i]) & 0xff] ^ (c >>> 8);
  }
  return (c ^ 0xffffffff) >>> 0;
}

function buildStoredZip(entries) {
  const localParts = [];
  const centralParts = [];
  let offset = 0;

  for (const entry of entries) {
    const nameBuf = Buffer.from(entry.name, "utf8");
    const dataBuf = Buffer.isBuffer(entry.data) ? entry.data : Buffer.from(entry.data, "utf8");
    const crc = crc32(dataBuf);

    const local = Buffer.alloc(30 + nameBuf.length);
    local.writeUInt32LE(0x04034b50, 0);
    local.writeUInt16LE(20, 4);
    local.writeUInt16LE(0, 6);
    local.writeUInt16LE(0, 8); // stored
    local.writeUInt16LE(0, 10);
    local.writeUInt16LE(0, 12);
    local.writeUInt32LE(crc, 14);
    local.writeUInt32LE(dataBuf.length, 18);
    local.writeUInt32LE(dataBuf.length, 22);
    local.writeUInt16LE(nameBuf.length, 26);
    local.writeUInt16LE(0, 28);
    nameBuf.copy(local, 30);

    const central = Buffer.alloc(46 + nameBuf.length);
    central.writeUInt32LE(0x02014b50, 0);
    central.writeUInt16LE(20, 4);
    central.writeUInt16LE(20, 6);
    central.writeUInt16LE(0, 8);
    central.writeUInt16LE(0, 10); // stored
    central.writeUInt16LE(0, 12);
    central.writeUInt16LE(0, 14);
    central.writeUInt32LE(crc, 16);
    central.writeUInt32LE(dataBuf.length, 20);
    central.writeUInt32LE(dataBuf.length, 24);
    central.writeUInt16LE(nameBuf.length, 28);
    central.writeUInt16LE(0, 30);
    central.writeUInt16LE(0, 32);
    central.writeUInt16LE(0, 34);
    central.writeUInt16LE(0, 36);
    central.writeUInt32LE(0, 38);
    central.writeUInt32LE(offset, 42);
    nameBuf.copy(central, 46);

    localParts.push(local, dataBuf);
    centralParts.push(central);
    offset += local.length + dataBuf.length;
  }

  const centralBuf = Buffer.concat(centralParts);
  const eocd = Buffer.alloc(22);
  eocd.writeUInt32LE(0x06054b50, 0);
  eocd.writeUInt16LE(0, 4);
  eocd.writeUInt16LE(0, 6);
  eocd.writeUInt16LE(entries.length, 8);
  eocd.writeUInt16LE(entries.length, 10);
  eocd.writeUInt32LE(centralBuf.length, 12);
  eocd.writeUInt32LE(offset, 16);
  eocd.writeUInt16LE(0, 20);

  return Buffer.concat([...localParts, centralBuf, eocd]);
}

function makePatternBuffer(size, seedByte) {
  const buf = Buffer.alloc(size);
  for (let i = 0; i < size; i++) {
    buf[i] = (seedByte + (i * 31)) & 0xff;
  }
  return buf;
}

const SMALL_BUF = makePatternBuffer(32 * 1024, 0x11);
const MEDIUM_BUF = makePatternBuffer(512 * 1024, 0x22);
const DUP_BUF = makePatternBuffer(64 * 1024, 0x33);
const BACKOFF_BUF = makePatternBuffer(64 * 1024, 0x44);
const FLAKY_BUF = makePatternBuffer(512 * 1024, 0x55);
const UNICODE_BUF = makePatternBuffer(16 * 1024, 0x66);
const RO_BUF = makePatternBuffer(16 * 1024, 0x77);
const EMPTY_BUF = Buffer.alloc(0);
const CORRUPT_ZIP_BUF = Buffer.from("PK\x03\x04CORRUPT_CHAOS_ARCHIVE_PAYLOAD_NOT_A_VALID_ZIP");
const CORRUPT_TAR_GZ_BUF = Buffer.from([0x1f, 0x8b, 0x08, 0x00, 0xde, 0xad, 0xbe, 0xef, 0x00, 0xff]);

const SAMPLE_ZIP_BUF = buildStoredZip([
  { name: "README.txt", data: "LeanGet chaos remote ZIP sample archive.\n" },
  { name: "docs/notes.txt", data: "Nested entry for selective extraction.\n".repeat(40) },
  { name: "data/blob-a.bin", data: makePatternBuffer(8192, 0x88) },
  { name: "data/blob-b.bin", data: makePatternBuffer(16384, 0x99) },
]);

// Unicode filename constructed via code points so this script stays ASCII-only.
const UNICODE_NAME =
  "chaos-" +
  String.fromCodePoint(0x00e4, 0x00f6, 0x00fc, 0x00df, 0x00e9, 0x2013, 0x2603, 0x4e2d, 0x6587) +
  "-" +
  "x".repeat(120) +
  ".bin";
const UNICODE_DISPOSITION =
  "attachment; filename=\"chaos-unicode-long.bin\"; filename*=UTF-8''" +
  encodeURIComponent(UNICODE_NAME);

const hits = new Map();
function bumpHit(key) {
  const n = (hits.get(key) || 0) + 1;
  hits.set(key, n);
  return n;
}

function parseRange(rangeHeader, totalLength) {
  if (!rangeHeader || !rangeHeader.startsWith("bytes=")) {
    return null;
  }
  const spec = rangeHeader.slice(6).split(",")[0].trim();
  const dash = spec.indexOf("-");
  if (dash < 0) return null;
  const startStr = spec.slice(0, dash).trim();
  const endStr = spec.slice(dash + 1).trim();

  if (startStr === "") {
    const suffix = Number.parseInt(endStr, 10);
    if (!Number.isFinite(suffix) || suffix <= 0) return null;
    const start = Math.max(0, totalLength - suffix);
    return { start, end: totalLength - 1 };
  }

  const start = Number.parseInt(startStr, 10);
  if (!Number.isFinite(start) || start < 0 || start >= totalLength) return null;
  const end = endStr === "" ? totalLength - 1 : Math.min(totalLength - 1, Number.parseInt(endStr, 10));
  if (!Number.isFinite(end) || end < start) return null;
  return { start, end };
}

function sendBuffer(req, res, buf, opts = {}) {
  const contentType = opts.contentType || "application/octet-stream";
  const etag = opts.etag || null;
  const acceptRanges = opts.acceptRanges !== false;
  const disposition = opts.disposition || null;
  const delayChunkMs = opts.delayChunkMs || 0;
  const chunkSize = opts.chunkSize || 16384;
  const cutAfterBytes = opts.cutAfterBytes || 0;

  if (acceptRanges) {
    res.setHeader("Accept-Ranges", "bytes");
  }
  if (etag) {
    res.setHeader("ETag", etag);
  }
  if (disposition) {
    res.setHeader("Content-Disposition", disposition);
  }
  res.setHeader("Content-Type", contentType);

  const ifRange = req.headers["if-range"];
  const allowRange = acceptRanges && (!ifRange || !etag || ifRange === etag);
  const range = allowRange ? parseRange(req.headers.range, buf.length) : null;

  let slice = buf;
  if (range) {
    slice = buf.subarray(range.start, range.end + 1);
    res.statusCode = 206;
    res.setHeader("Content-Range", `bytes ${range.start}-${range.end}/${buf.length}`);
  } else {
    res.statusCode = 200;
  }
  res.setHeader("Content-Length", String(slice.length));

  if (req.method === "HEAD" || slice.length === 0) {
    res.end();
    return;
  }

  if (delayChunkMs <= 0 && cutAfterBytes <= 0) {
    res.end(slice);
    return;
  }

  let pos = 0;
  let sent = 0;
  let closed = false;
  req.on("close", () => {
    closed = true;
  });

  const pump = () => {
    if (closed || res.writableEnded) return;
    if (cutAfterBytes > 0 && sent >= cutAfterBytes) {
      res.socket?.destroy();
      return;
    }
    const nextEnd = Math.min(slice.length, pos + chunkSize);
    const chunk = slice.subarray(pos, nextEnd);
    pos = nextEnd;
    sent += chunk.length;
    res.write(chunk);
    if (pos >= slice.length) {
      res.end();
    } else if (delayChunkMs > 0) {
      setTimeout(pump, delayChunkMs);
    } else {
      setImmediate(pump);
    }
  };
  pump();
}

const server = http.createServer((req, res) => {
  const url = new URL(req.url || "/", "http://127.0.0.1");
  const pathname = url.pathname;

  if (pathname === "/__shutdown") {
    res.statusCode = 200;
    res.end("bye");
    setTimeout(() => server.close(() => process.exit(0)), 25);
    return;
  }

  if (pathname === "/__health") {
    res.statusCode = 200;
    res.setHeader("Content-Type", "application/json");
    res.end(JSON.stringify({ ok: true, hits: Object.fromEntries(hits) }));
    return;
  }

  if (pathname === "/ok/small.bin") {
    sendBuffer(req, res, SMALL_BUF, { etag: "\"small-v1\"" });
    return;
  }

  if (pathname === "/ok/medium.bin") {
    const fast = url.searchParams.get("fast") === "1";
    sendBuffer(req, res, MEDIUM_BUF, {
      etag: "\"medium-v1\"",
      chunkSize: 16384,
      delayChunkMs: fast ? 0 : 120,
    });
    return;
  }

  if (pathname === "/ok/dup.bin") {
    sendBuffer(req, res, DUP_BUF, { etag: "\"dup-v1\"" });
    return;
  }

  if (pathname === "/ok/sample.zip") {
    sendBuffer(req, res, SAMPLE_ZIP_BUF, {
      contentType: "application/zip",
      etag: "\"sample-zip-v1\"",
    });
    return;
  }

  if (pathname === "/hostile/empty.bin") {
    sendBuffer(req, res, EMPTY_BUF, { etag: "\"empty-v1\"", acceptRanges: false });
    return;
  }

  if (pathname === "/hostile/corrupt.zip") {
    sendBuffer(req, res, CORRUPT_ZIP_BUF, {
      contentType: "application/zip",
      etag: "\"corrupt-zip-v1\"",
    });
    return;
  }

  if (pathname === "/hostile/corrupt.tar.gz") {
    sendBuffer(req, res, CORRUPT_TAR_GZ_BUF, {
      contentType: "application/gzip",
      etag: "\"corrupt-tgz-v1\"",
    });
    return;
  }

  if (pathname === "/hostile/backoff-429.bin") {
    const n = bumpHit(pathname);
    if (n <= 2) {
      res.statusCode = 429;
      res.setHeader("Retry-After", "1");
      res.end("Too Many Requests");
      return;
    }
    sendBuffer(req, res, BACKOFF_BUF, { etag: "\"b429-v1\"" });
    return;
  }

  if (pathname === "/hostile/backoff-503.bin") {
    const n = bumpHit(pathname);
    if (n <= 2) {
      res.statusCode = 503;
      res.setHeader("Retry-After", "1");
      res.end("Service Unavailable");
      return;
    }
    sendBuffer(req, res, BACKOFF_BUF, { etag: "\"b503-v1\"" });
    return;
  }

  if (pathname === "/hostile/ranged-429.bin") {
    // Succeeds on initial HEAD/probe; returns 429 once on the first ranged GET
    // to exercise LeanGet's active segment backoff/retry path (src/core/ranged.rs).
    if (req.method === "GET" && req.headers.range) {
      const n = bumpHit(pathname);
      if (n === 1) {
        res.statusCode = 429;
        res.setHeader("Retry-After", "1");
        res.end("Too Many Requests");
        return;
      }
    }
    sendBuffer(req, res, BACKOFF_BUF, { etag: "\"r429-v1\"" });
    return;
  }

  if (pathname === "/hostile/flaky-range.bin") {
    const n = bumpHit(pathname);
    // Cut after 72 KiB (> LeanGet's 64 KiB MIN_EOF_RETRY_BYTES) so the retry +
    // If-Range ETag-change restart path is genuinely exercised instead of failing fast.
    if (req.method === "GET" && req.headers.range && n <= 2) {
      sendBuffer(req, res, FLAKY_BUF, {
        etag: "\"flaky-v1\"",
        chunkSize: 16384,
        cutAfterBytes: 72 * 1024,
      });
      return;
    }
    sendBuffer(req, res, FLAKY_BUF, {
      etag: n <= 2 ? "\"flaky-v1\"" : "\"flaky-v2\"",
    });
    return;
  }

  if (pathname === "/hostile/unicode-long.bin") {
    sendBuffer(req, res, UNICODE_BUF, {
      etag: "\"unicode-v1\"",
      disposition: UNICODE_DISPOSITION,
    });
    return;
  }

  if (pathname === "/hostile/auth-403.bin") {
    res.statusCode = 403;
    res.end("Forbidden");
    return;
  }

  if (pathname === "/hostile/readonly.bin") {
    sendBuffer(req, res, RO_BUF, { etag: "\"ro-v1\"" });
    return;
  }

  res.statusCode = 404;
  res.end("Not Found");
});

server.listen(0, "127.0.0.1", () => {
  const addr = server.address();
  const port = typeof addr === "object" && addr ? addr.port : 0;
  const baseUrl = `http://127.0.0.1:${port}`;
  const ready = {
    port,
    baseUrl,
    corpus: {
      small: `${baseUrl}/ok/small.bin`,
      medium: `${baseUrl}/ok/medium.bin`,
      dup: `${baseUrl}/ok/dup.bin`,
      sampleZip: `${baseUrl}/ok/sample.zip`,
      empty: `${baseUrl}/hostile/empty.bin`,
      corruptZip: `${baseUrl}/hostile/corrupt.zip`,
      corruptTarGz: `${baseUrl}/hostile/corrupt.tar.gz`,
      backoff429: `${baseUrl}/hostile/backoff-429.bin`,
      backoff503: `${baseUrl}/hostile/backoff-503.bin`,
      ranged429: `${baseUrl}/hostile/ranged-429.bin`,
      flakyRange: `${baseUrl}/hostile/flaky-range.bin`,
      unicodeLong: `${baseUrl}/hostile/unicode-long.bin`,
      auth403: `${baseUrl}/hostile/auth-403.bin`,
      readonly: `${baseUrl}/hostile/readonly.bin`,
    },
  };
  process.stdout.write(JSON.stringify(ready) + "\n");
});
