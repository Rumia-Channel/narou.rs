// Test-only wrapper for the delivery (reader) Worker.
//
// The reader must never write the shared source data: no D1 write and no S3
// source PUT/DELETE. This wrapper keeps the real Rust Worker (same artifact as
// the writer) but rejects every D1 write statement, so a lazy initialization
// (content_backend marker, attribute backfill, ...) cannot pass unnoticed.
//
// Rejected statements are reported two ways:
//   - `GET /__probe__/d1-writes` returns the attempts seen by this isolate.
//   - every attempt is also POSTed to `NAROU_READ_PROBE_REPORT`, because
//     workerd isolates do not share module state.
import worker from '../build/worker/shim.mjs';
export * from '../build/worker/shim.mjs';

const WRITE_STATEMENT = /\b(?:INSERT|UPDATE|DELETE|REPLACE|CREATE|DROP|ALTER|TRUNCATE)\b/i;

const attempts = [];
let reportEndpoint = null;

function record(sql) {
  const entry = { sql: String(sql).replace(/\s+/g, ' ').trim().slice(0, 300), at: Date.now() };
  attempts.push(entry);
  if (reportEndpoint) {
    // 別 isolate でも拾えるよう fixture へ直ちに報告する。
    fetch(reportEndpoint, {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify(entry),
    }).catch(() => {});
  }
  return entry;
}

const delay = ms => new Promise(resolve => setTimeout(resolve, ms));

function guardedDatabase(database, reads, delayed) {
  const instrument = (statement, transfer, inline) => new Proxy(statement, {
    get(target, name) {
      if (name === 'bind') return (...values) => {
        if (transfer) {
          if (values.some(key => /\/(setting\.ini|replace\.txt|converter\.yaml)$/.test(key))) reads.settings++;
          if (values.some(key => String(key).startsWith('.narou-staging/'))) reads.staging++;
        }
        if (inline && values.some(key => String(key).includes('/本文/'))) reads.inlineSections++;
        return instrument(target.bind(...values), false, false);
      };
      if (['first', 'all', 'raw', 'run'].includes(name)) return async (...args) => {
        reads.calls++;
        if (delayed) await delay(170);
        return target[name](...args);
      };
      const value = Reflect.get(target, name, target);
      return typeof value === 'function' ? value.bind(target) : value;
    },
  });
  const wrapStatement = (statement, sql) => {
    const executable = sql.replace(/'(?:''|[^'])*'|"(?:""|[^"])*"|--[^\n]*|\/\*[\s\S]*?\*\//g, '');
    if (WRITE_STATEMENT.test(executable)) {
      record(sql);
      throw new Error(`read worker probe: D1 write rejected: ${sql}`);
    }
    if (reads) {
      if (/FROM content_objects WHERE object_key\s*=/i.test(executable)) reads.singleContent++;
      if (/WITH cover_candidates/i.test(executable)) reads.coverBatches++;
      const single = /FROM transfer_object_refs WHERE object_key\s*=/i.test(executable);
      const batch = /SELECT object_key,blob_key,.*FROM transfer_object_refs WHERE object_key IN/i.test(executable);
      if (single) reads.singleTransfer++;
      if (batch) reads.transferBatches++;
      if (/SELECT \* FROM content_objects WHERE object_key IN/i.test(executable)) reads.contentBatches++;
      return instrument(statement, single || batch, /SELECT size,encoding,crc32,CASE WHEN size BETWEEN/i.test(executable));
    }
    return statement;
  };
  const wrap = (target) =>
    new Proxy(target, {
      get(target, name) {
        if (name === 'constructor') return target.constructor;
        if (name === 'prepare') {
          return (sql) => wrapStatement(target.prepare(sql), sql);
        }
        if (name === 'exec') {
          return (sql) => {
            record(sql);
            throw new Error(`read worker probe: D1 exec rejected: ${sql}`);
          };
        }
        if (name === 'batch') {
          return async statements => {
            if (reads) reads.calls++;
            if (delayed) await delay(170);
            return target.batch(statements);
          };
        }
        if (name === 'withSession') {
          return (...args) => wrap(target.withSession(...args));
        }
        const value = Reflect.get(target, name, target);
        return typeof value === 'function' ? value.bind(target) : value;
      },
    });
  return wrap(database);
}

export default class ReadWorkerProbe extends worker {
  async fetch(request) {
    const url = new URL(request.url);
    if (url.pathname.startsWith('/__writer/')) {
      url.pathname = url.pathname.slice('/__writer'.length);
      return this.env.NAROU_WRITER.fetch(new Request(url, request));
    }
    if (url.pathname === '/__probe__/d1-writes') {
      return Response.json({ attempts });
    }
    const env = { ...this.env };
    if (request.headers.get('x-test-metadata-only') === '1') {
      delete env.NAROU_WRITER;
      delete env.S3_BUCKET;
    }
    reportEndpoint = env.NAROU_READ_PROBE_REPORT ?? null;
    const delayed = request.headers.get('x-test-epub-reads') === 'delayed';
    if (delayed && env.NAROU_WRITER) {
      const writer = env.NAROU_WRITER;
      env.NAROU_WRITER = new Proxy(writer, {
        get(target, name) {
          if (name === 'fetch') return async (...args) => {
            await delay(170);
            return writer.fetch(...args);
          };
          return Reflect.get(target, name, target);
        },
      });
    }
    const reads = delayed || request.headers.get('x-test-epub-reads') === '1'
      ? { singleContent: 0, singleTransfer: 0, contentBatches: 0, transferBatches: 0, coverBatches: 0, settings: 0, staging: 0, inlineSections: 0, calls: 0 } : null;
    if (env.DB) env.DB = guardedDatabase(env.DB, reads, delayed);
    const response = await new worker(this.ctx, env).fetch(request);
    if (!reads) return response;
    const measured = new Response(response.body, response);
    measured.headers.set('x-test-epub-reads', JSON.stringify(reads));
    return measured;
  }
}
