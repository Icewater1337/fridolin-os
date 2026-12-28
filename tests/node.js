// Node: network, threads, children, file watching, compression, streams.
const assert = require('assert'), fs = require('fs'), os = require('os'), path = require('path'), http = require('http'), net = require('net')
const { Worker, isMainThread, parentPort, workerData } = require('worker_threads'), { spawn, execFileSync } = require('child_process')
if (!isMainThread) { let n = 0; for (let i = 0; i < 3e6; i++) n = (n + i * workerData) % 1000003; parentPort.postMessage(n); return }
const tests = {
  async http() {
    const s = http.createServer((q, r) => q.pipe(r)); await new Promise(r => s.listen(0, '127.0.0.1', r)); const body = 'x'.repeat(3e6)
    const all = await Promise.all([...Array(8)].map(async () => (await (await fetch(`http://127.0.0.1:${s.address().port}/`, { method: 'POST', body })).text()).length))
    assert.deepStrictEqual(all, Array(8).fill(3e6)); s.closeAllConnections(); s.close()
  },
  async unixSocket() {
    const p = path.join(os.tmpdir(), 'n.sock'); fs.rmSync(p, { force: true }); const s = net.createServer(c => c.pipe(c)).listen(p); await new Promise(r => s.on('listening', r))
    const c = net.connect(p); c.write('hello'); const d = await new Promise(r => c.once('data', r)); assert.equal(String(d), 'hello'); c.destroy(); s.close()
  },
  async threads() {
    const w = [1, 2, 3].map(k => new Promise((r, j) => { const x = new Worker(__filename, { workerData: k }); x.on('message', r); x.on('error', j) })); assert.equal((await Promise.all(w)).length, 3)
  },
  async children() {
    assert.equal(execFileSync(process.execPath, ['-p', '6*7']).toString().trim(), '42')
    const c = spawn('cat'); c.stdin.write('a'); let got = ''; c.stdout.on('data', d => { got += d; if (got == 'a') c.stdin.end('b') }); await new Promise(r => c.on('close', r)); assert.equal(got, 'ab')
    const k = spawn('sleep', ['60']); setTimeout(() => k.kill(), 50); assert.equal(await new Promise(r => k.on('exit', (c, s) => r(s))), 'SIGTERM')
  },
  async watch() {
    const d = fs.mkdtempSync(path.join(os.tmpdir(), 'w')); const w = fs.watch(d); const e = new Promise(r => w.on('change', (t, f) => f == 'seen' && r())); fs.writeFileSync(path.join(d, 'seen'), '1'); await e; w.close()
  },
  async files() {
    const d = fs.mkdtempSync(path.join(os.tmpdir(), 'f')), z = require('zlib'), b = require('crypto').randomBytes(4e6); const p = path.join(d, 'x')
    await require('stream/promises').pipeline(require('stream').Readable.from([b]), z.createGzip(), fs.createWriteStream(p)); assert(z.gunzipSync(fs.readFileSync(p)).equals(b))
    await fs.promises.rename(p, p + 'y'); await fs.promises.rm(d, { recursive: true }); assert(!fs.existsSync(d))
  },
  async timers() { const t = Date.now(); await new Promise(r => setTimeout(r, 200)); const n = Date.now() - t; assert(n >= 198 && n < 1000, n) },
}
;(async () => { for (const [n, f] of Object.entries(tests)) { await f(); console.log('ok  ', n) } console.log('NODE PASS') })().catch(e => { console.log('FAIL', e); process.exit(1) })
