// Standalone integration checks. Host capabilities below never access the network,
// the user's login state, or any real service or executable.
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { WASI } from 'node:wasi';
import assert from 'node:assert/strict';

const dir = process.argv[2] || '.';
const config = JSON.parse(fs.readFileSync(path.join(dir, 'config.json'), 'utf8').replace(/^\uFEFF/, ''));
const entry = fs.existsSync(path.join(dir, 'main.wasm'))
  ? path.join(dir, 'main.wasm')
  : path.join(dir, 'target/wasm32-wasip1/release/main.wasm');
const mod = new WebAssembly.Module(fs.readFileSync(entry));
const sandbox = fs.mkdtempSync(path.join(os.tmpdir(), 'td-wasi-review-'));
const input = path.join(sandbox, 'in'),
  output = path.join(sandbox, 'out');
process.on('exit', () => {
  for (const p of [input, output]) if (fs.existsSync(p)) fs.unlinkSync(p);
  fs.rmdirSync(sandbox);
});
function invoke(params, method = 'request') {
  fs.writeFileSync(input, JSON.stringify({ id: 1, method, params }));
  const stdin = fs.openSync(input, 'r'),
    stdout = fs.openSync(output, 'w');
  try {
    const wasi = new WASI({
      version: 'preview1',
      stdin,
      stdout,
      returnOnExit: true,
      args: ['main.wasm'],
      env: {},
      preopens: {},
    });
    assert.equal(wasi.start(new WebAssembly.Instance(mod, wasi.getImportObject())), 0);
  } finally {
    fs.closeSync(stdin);
    fs.closeSync(stdout);
  }
  const msg = JSON.parse(fs.readFileSync(output, 'utf8'));
  assert(!msg.error, JSON.stringify(msg.error));
  return msg;
}
const manifest = invoke({}, 'manifest').manifest;
assert.equal(manifest.version, config.version);
const controls = config.plugin_setting.controls;
const key = 'follow_app';
const setting = controls.find((c) => c.key === key);
assert.equal(setting?.field, 'bool');
assert.equal(setting?.default, 'false');
assert.equal(config.plugin_setting.on_start, 'autostart');
const defaults = Object.fromEntries(
  controls.filter((c) => c.kind === 'field' && c.default).map((c) => [c.key, '' + c.default]),
);
console.log(
  'WASM',
  manifest.version,
  'setting',
  setting?.key,
  setting?.field,
  'default',
  setting?.default,
);
const d = 'C:\\data',
  root = d + '\\plugins\\teldrive';
const sum = '1'.repeat(64),
  exeSha = '2'.repeat(64),
  name = 'teldrive-9.9.9-windows-amd64.zip';
const synthetic = {
  root,
  version: '2.1.7',
  port: 8080,
  pgport: 5432,
  mode: 'existing',
  db_url: 'postgres://example.invalid/test',
  signing_key: '9'.repeat(64),
  data_key: Buffer.alloc(32, 3).toString('base64'),
  api_key: 'test-value',
  proc: { handle: 'teldrive#1', pid: 9421 },
};
function run(action, opt = {}) {
  const isLinux = !!opt.linux;
  const baseDir = isLinux ? '/home/alice/.config/rcgui' : d;
  const defaultRoot = isLinux ? baseDir + '/plugins/teldrive' : root;
  const pkgName = isLinux ? 'teldrive-9.9.9-linux-amd64.tar.gz' : name;
  const mode = opt.mode ?? 'existing';
  const form = {
    ...defaults,
    root: opt.root ?? defaultRoot,
    port: '' + (opt.port ?? 8080),
    pg_port: '' + (opt.pgport ?? 5432),
    db_mode: mode,
    db_url: mode === 'existing' ? synthetic.db_url : '',
    ...opt.form,
  };
  if ('follow' in opt) form[key] = opt.follow;
  const db =
    mode === 'existing'
      ? synthetic.db_url
      : 'postgres://postgres:postgres' + '@127.0.0.1:' + form.pg_port + '/teldrive?sslmode=disable';
  const kv = {
    form: structuredClone(form),
    ...(!opt.empty
      ? {
          _state: {
            ...structuredClone(synthetic),
            root: form.root,
            mode,
            db_url: db,
            port: +form.port,
            pgport: +form.pg_port,
            ...opt.saved,
          },
        }
      : {}),
  };
  const yaml =
    opt.yaml ??
    'http:\r\n  address: 127.0.0.1:' +
      (opt.configPort ?? form.port) +
      '\r\ndatabase:\r\n  schema: teldrive\r\n  url: "' +
      db +
      '"\r\ntelegram:\r\n  backend: remote\r\nsecurity:\r\n  signing-key: "' +
      synthetic.signing_key +
      '"\r\n  data-key: "' +
      synthetic.data_key +
      '"\r\nlogging:\r\n  log-level: info\r\n';
  const calls = [],
    starts = [],
    live = new Set([
      ...(opt.owned ? ['teldrive#1'] : []),
      ...(opt.ownedPg ? ['pg#1'] : []),
    ]);
  let state = null,
    provided = null,
    retries = 0,
    pg = !!opt.pg,
    server = !!opt.open,
    pgDelay = opt.pgDelay ?? 0,
    // 进程已经退掉、端口还没释放的探测次数（Windows 上 taskkill 之后有滞后）。
    portLag = opt.portLag ?? 0;
  const answer = ({ cap, key: k, params: p }) => {
    switch (cap) {
      case 'kv.get_all':
        return structuredClone(kv);
      case 'kv.get':
        return { value: kv[p.key] };
      case 'env.info':
        return {
          data_dir: baseDir,
          arch: opt.arch ?? 'x86_64',
          os: isLinux ? 'linux' : 'windows',
          elevated: !!opt.elevated,
        };
      case 'fs.meta': {
        const present =
          !(opt.absent ?? []).some((x) => p.path.toLowerCase().endsWith(x.toLowerCase())) && !opt.fresh;
        if (opt.metaError && (p.path.endsWith('teldrive.exe') || p.path.endsWith('/teldrive'))) {
          return { _error: 'access denied' };
        }
        const isDir =
          present &&
          ((!!opt.directory && p.path.endsWith(opt.directory)) ||
            /[\\/](pgdata|pgsql|bin|logs)$/.test(p.path));
        return {
          path: p.path,
          exists: present,
          is_file: present && !isDir,
          is_dir: isDir,
          size: present && !p.path.endsWith(opt.zero || '__') ? 12345 : 0,
        };
      }
      case 'net.port_open': {
        // 便携库端口与服务端口分开算：升级时会单独探库端口，判断要不要临时起库。
        if (+p.port === +form.pg_port) return { open: pg && pgDelay-- <= 0 };
        // 进程已经不在、端口还没释放时，头几次探测仍报「开着」。
        if (!server && portLag > 0) {
          portLag--;
          return { open: true };
        }
        return { open: server };
      }
      case 'http.download':
        return { path: p.dest, sha256: sum, bytes: 111 };
      case 'fs.read_text':
        return p.path.endsWith('config.yaml') &&
          (opt.readErr || opt.fresh || opt.absent?.includes('config.yaml'))
          ? { _error: 'simulated read error' }
          : { text: p.path.endsWith('config.yaml') ? yaml : sum + '  ' + pkgName + '\n' };
      case 'fs.sha256':
        return { sha256: exeSha, size: 9999 };
      case 'fs.pe_info':
        return { ok: true, machine: 'amd64', bits: isLinux ? 'ELF64' : '64', subsystem: isLinux ? 'elf' : 'console' };
      case 'fs.find':
        return { found: true, path: p.dir + (isLinux ? '/' : '\\') + p.name };
      case 'fs.write_text':
        return opt.badWrite && p.path.endsWith('config.yaml') ? { _error: 'write failed' } : { ok: true };
      case 'fs.mkdir':
      case 'fs.remove':
      case 'fs.copy':
      case 'fs.unzip':
        return { ok: true, files: 1 };
      case 'proc.run': {
        // 本机真实版本：teldrive.exe version 的输出。
        if ((p.args || []).includes('version')) {
          return { code: 0, stdout: opt.version ?? 'teldrive 2.0.14\n- commit: 1a2b3c4\n', stderr: '' };
        }
        const script = JSON.stringify(p.args || []);
        // 兜底脚本按段处理：带 TD= 才停 teldrive，带 PG= 才停便携库。一刀切同时
        // 关两个会掩盖「只停了一侧」的缺陷。
        if (script.includes('TD=') || script.includes('PG=')) {
          const out = [];
          if (script.includes('TD=')) {
            if (opt.killSkip) out.push('TD=SKIP');
            else {
              server = false;
              out.push('TD=KILLED 6260');
            }
          }
          if (script.includes('PG=')) {
            if (opt.killSkip) out.push('PG=SKIP');
            else {
              pg = false;
              out.push('PG=KILLED 5764');
            }
          }
          return { code: 0, stdout: out.join('\n'), stderr: '' };
        }
        if (script.includes('taskkill') || script.includes('kill -TERM')) {
          // 单 pid 核验停服（升级流程）：只在那个 pid 的映像路径确实是本插件的
          // exe 时才回 KILLED。
          if (opt.killSkip) return { code: 0, stdout: 'SKIP', stderr: '' };
          server = false;
          return { code: 0, stdout: 'KILLED', stderr: '' };
        }
        // 等便携库端口的有界轮询（升级流程里 pg_port_wait_need 发的那个脚本）：
        // 只有它带 PG_READY / PG_TIMEOUT。
        if (script.includes('PG_READY')) {
          // 宿主超时把 proc.run 杀掉：只有 _error，没有 stdout（真实宿主就是这个形状）。
          if (opt.pgWaitError) return { _error: 'proc.run timed out after 30000ms' };
          if (opt.pgWaitFails) {
            return { code: 1, stdout: 'PG_TIMEOUT', stderr: '' };
          }
          pg = true;
          return { code: 0, stdout: 'PG_READY', stderr: '' };
        }
        return {
          code: opt.rollback && k === 'health' ? 1 : 0,
          stdout:
            k === 'health'
              ? opt.rollback
                ? 'TIMEOUT'
                : 'READY 200 ok'
              : 'hex=' + 'a'.repeat(64) + '\nb64=' + 'b'.repeat(44) + '\n',
          stderr: '',
        };
      }
      case 'proc.start': {
        starts.push(p);
        // 便携库与 teldrive 分开记账：升级流程会临时起库，只有这样才能断言
        // 「库起来了 / 库停掉了 / 没有起第二个库」。句柄前缀也分开，proc.stop
        // 才能按句柄分辨关的是哪一个。
        const isPg = p.program.endsWith('postgres.exe') || p.program.endsWith('/postgres');
        if (isPg) pg = true;
        else if (p.program.endsWith('teldrive.exe') || p.program.endsWith('/teldrive')) server = true;
        const handle = (isPg ? 'pg#' : 'teldrive#') + (8 + starts.length);
        live.add(handle);
        return { pid: 9000 + starts.length, handle };
      }
      case 'proc.stop': {
        // 句柄随 RCGUI 重启失效时宿主给 {stopped:false}（或直接报错），进程还在跑。
        if (opt.stopError) return { _error: 'no such handle' };
        if (opt.staleHandle) return { stopped: false };
        // 临时库停不掉：句柄有效，但宿主回 stopped:false，进程仍在跑。
        if (opt.pgStopStuck && String(p.handle).startsWith('pg')) return { stopped: false };
        // 按句柄区分停的是谁：teldrive 的句柄只关服务端口，便携库的句柄只关库端口。
        // 一刀切同时关两个会掩盖单侧漏停的缺陷。
        const stopped = live.delete(p.handle);
        if (stopped) {
          if (String(p.handle).startsWith('pg')) pg = false;
          else server = false;
        }
        return { stopped };
      }
      case 'proc.status':
        return { running: live.has(p.handle), known: live.has(p.handle), pid: 9421 };
      case 'http.text': {
        // 校验文件走内存（http.text）而不是下载到盘上：check_update 必须零落盘。
        if (p.url.endsWith('teldrive_checksums.txt')) {
          return opt.sumsFail ? { _error: 'simulated timeout' } : { status: 200, body: sum + '  ' + pkgName + '\n' };
        }
        if (p.url.includes('api.github.com')) {
          return opt.apiFail
            ? { status: 503, body: '' }
            : {
                status: 200,
                body: JSON.stringify({
                  tag_name: 'v9.9.9',
                  html_url: 'https://github.com/tgdrive/teldrive/releases/tag/v9.9.9',
                  assets: [{ name: pkgName }, { name: 'teldrive_checksums.txt' }],
                }),
              };
        }
        // 启动后的 /health/live：只有它用得上 unready 重试。
        return { status: retries++ < (opt.unready || 0) ? 503 : 200, body: 'ok' };
      }
      case 'rclone.call': {
        if (p.method === 'core/version') {
          return { goTags: isLinux ? 'none' : 'cmount' };
        }
        return {};
      }
      default:
        throw Error('unexpected ' + cap);
    }
  };
  for (let round = 1; round <= 16; round++) {
    // 宿主每次调用都带 now：{unix, unix_ms, local, date, time, tz_offset_min}。
    const now = opt.now === undefined ? undefined : { unix: opt.now, local: '2023-11-14T22:13:20' };
    const msg = invoke({ action, form, provided, state, lang: 'zh', now });
    if (msg.need?.length) {
      provided = {};
      state = msg.state;
      for (const item of msg.need) {
        calls.push(item);
        provided[item.key || item.cap] = answer(item);
      }
      continue;
    }
    assert(msg.result, 'empty result at ' + state?.step);
    for (const op of msg.ops ?? []) if (op.op === 'kv.set') kv[op.key] = op.value;
    const body = msg.result.body;
    return {
      kv,
      body,
      calls,
      starts,
      round,
      dl: calls.filter((c) => c.cap === 'http.download').map((c) => path.posix.basename(c.params.dest.replace(/\\/g, '/'))),
      log: calls.map((c) => c.cap + '/' + c.key),
    };
  }
  throw Error('host round limit exceeded, next step ' + state?.step);
}
let failures = 0,
  passed = 0;
function test(title, action, opt, verify) {
  let r;
  try {
    r = run(action, opt);
    verify(r);
    passed++;
    console.log('PASS', title, r.round + 'r');
  } catch (e) {
    failures++;
    console.log(
      'FAIL',
      title,
      e.message.slice(0, 230),
      r?.body?.status || '',
      r?.dl,
      r?.starts.map((p) => [path.win32.basename(p.program), p.keep_on_exit]),
    );
    if (process.env.TRACE) console.log(r?.log?.join(' '));
  }
}
function safe(r) {
  const writes = r.calls.filter(
    (c) =>
      ['http.download', 'fs.unzip', 'fs.copy', 'fs.write_text', 'fs.remove', 'proc.stop'].includes(
        c.cap,
      ) ||
      (c.cap === 'proc.run' &&
        /secrets.ps1|pg.ps1|tar.exe|taskkill|initdb/i.test(JSON.stringify(c.params))),
  );
  assert.equal(writes.length, 0, 'unexpected ' + writes.map((n) => n.cap + '/' + n.key));
  for (const k of ['version', 'signing_key', 'data_key', 'api_key'])
    assert.equal(r.kv._state[k], synthetic[k], k);
}
function started(r, keep, n = 1) {
  assert.equal(r.starts.length, n, 'startup count');
  assert(r.starts.at(-1).program.endsWith('\\bin\\teldrive.exe'));
  assert.equal(r.starts.at(-1).keep_on_exit, keep, 'keep_on_exit');
  assert.notEqual(r.body.lamp, 'err', r.body.status);
}
function idle(r) {
  assert(
    !r.calls.some((c) => ['proc.start', 'proc.stop', 'http.download', 'fs.write_text'].includes(c.cap)),
  );
  assert.notEqual(r.body.lamp, 'err', r.body.status);
}
test('existing + stopped', 'deploy', {}, (r) => {
  safe(r);
  started(r, true);
});
test('existing + running', 'deploy', { open: true }, (r) => {
  safe(r);
  idle(r);
});
test('cached portable database', 'deploy', { mode: 'portable', follow: 'true' }, (r) => {
  safe(r);
  started(r, false, 2);
});
test(
  'custom path/port + saved database',
  'deploy',
  { root: 'D:\\本地 安装', port: 9191, saved: { root: 'D:\\本地 安装' }, form: { db_url: '' } },
  (r) => {
    safe(r);
    started(r, true);
    assert(r.starts[0].args.includes('D:\\本地 安装\\config.yaml'));
    assert(r.calls.some((c) => c.params.url?.includes(':9191/health/')));
  },
);
test(
  'only exe present',
  'deploy',
  { empty: true, absent: ['config.yaml', 'rclone.exe', 'PG_VERSION', 'postgres.exe', 'initdb.exe'] },
  (r) => {
    assert(!r.dl.includes('teldrive.zip'));
    assert(!r.calls.some((c) => c.params.to?.endsWith('\\teldrive.exe')));
    started(r, true);
  },
);
test('clean install', 'deploy', { empty: true, fresh: true, follow: 'true' }, (r) => {
  assert.deepEqual(r.dl.sort(), ['rclone.zip', 'teldrive.zip']);
  started(r, false);
});
test(
  'clean portable + retries',
  'deploy',
  { empty: true, fresh: true, mode: 'portable', unready: 3 },
  (r) => {
    assert.equal(r.dl.length, 3);
    assert.equal(r.calls.filter((c) => c.key === 'secret').length, 1);
    started(r, true, 2);
  },
);
test(
  'cold install with maximum retries',
  'deploy',
  { mode: 'portable', fresh: true, empty: true, pgDelay: 3, unready: 3, follow: 'true' },
  (r) => {
    started(r, false, 2);
    assert(r.starts.every((p) => !p.keep_on_exit));
    assert(r.round <= 16);
  },
);
test('autostart omitted', 'autostart', {}, idle);
test('autostart disabled', 'autostart', { follow: 'false' }, idle);
test('autostart enabled', 'autostart', { follow: 'true' }, (r) => {
  safe(r);
  started(r, false);
});
test('autostart + running', 'autostart', { follow: 'true', open: true }, (r) => {
  safe(r);
  idle(r);
});
test('autostart before install', 'autostart', { follow: 'true', empty: true, fresh: true }, idle);
test('autostart missing config', 'autostart', { follow: 'true', absent: ['config.yaml'] }, (r) => {
  safe(r);
  idle(r);
});
test('refresh is read-only', 'state', { follow: 'true' }, (r) => {
  safe(r);
  idle(r);
});
test('manual enabled', 'start', { follow: 'true' }, (r) => started(r, false));
test('manual disabled', 'start', { follow: 'false' }, (r) => started(r, true));
test('upgrade restart', 'update', { follow: 'true', owned: true, open: true }, (r) => started(r, false));
test('upgrade rollback', 'update', { follow: 'true', owned: true, open: true, rollback: true }, (r) => {
  assert.equal(r.starts.length, 2);
  assert(r.starts.every((p) => p.keep_on_exit === false));
});
test(
  'proxy change restart',
  'proxy_apply',
  { follow: 'true', owned: true, open: true, form: { proxy: 'socks5://127.0.0.1:1080' } },
  (r) => started(r, false),
);
test('only rclone missing', 'deploy', { absent: ['rclone.exe'] }, (r) => {
  assert.deepEqual(r.dl, ['rclone.zip']);
  assert(!r.calls.some((c) => c.params.to?.endsWith('\\teldrive.exe')));
  started(r, true);
});
test('only teldrive missing', 'deploy', { absent: ['teldrive.exe'] }, (r) => {
  assert.deepEqual(r.dl, ['teldrive.zip']);
  started(r, true);
});
test('root-level binaries', 'deploy', { absent: ['bin\\teldrive.exe', 'bin\\rclone.exe'] }, (r) => {
  assert.equal(r.dl.length, 0);
  assert(r.calls.some((c) => c.cap === 'fs.copy' && c.params.from === root + '\\teldrive.exe'));
  started(r, true);
});
test('existing config without saved state', 'deploy', { empty: true }, (r) => {
  assert.equal(r.dl.length, 0);
  assert(!r.calls.some((c) => c.cap === 'fs.write_text' && c.params.path.endsWith('config.yaml')));
  started(r, true);
});
test('directory named teldrive.exe', 'deploy', { directory: 'teldrive.exe' }, (r) =>
  assert(r.dl.includes('teldrive.zip') || r.body.lamp === 'err'),
);
test('zero-length executable', 'deploy', { zero: 'teldrive.exe' }, (r) =>
  assert(r.dl.includes('teldrive.zip') || r.body.lamp === 'err'),
);
test('do not replace unreadable config', 'deploy', { readErr: true }, (r) =>
  assert(!r.calls.some((c) => c.cap === 'fs.write_text' && c.params.path.endsWith('config.yaml'))),
);
test(
  'non-default deployment ports',
  'deploy',
  { mode: 'portable', empty: true, fresh: true, port: 9012, pgport: 6543, pgDelay: 1, unready: 3 },
  (r) => {
    started(r, true, 2);
    assert(r.starts[0].args.includes('6543'));
    assert.equal(r.kv._state.port, 9012);
    assert.equal(r.kv._state.pgport, 6543);
    assert(r.calls.some((c) => c.params.url?.includes(':9012/health/')));
  },
);
test(
  'autostart after portable recovery',
  'autostart',
  { mode: 'portable', pgDelay: 1, follow: 'true' },
  (r) => {
    safe(r);
    started(r, false, 2);
    assert(r.starts.every((p) => p.keep_on_exit === false));
    assert(r.calls.filter((c) => c.cap === 'net.port_open' && c.params.port === 5432).length >= 3);
  },
);
test('autostart with external PG', 'autostart', { mode: 'portable', pg: true, follow: 'true' }, (r) => {
  safe(r);
  started(r, false, 1);
});
test(
  'disabled despite earlier enabled state',
  'autostart',
  { follow: 'false', saved: { follow_app: true } },
  idle,
);
test('config changed reuses keys', 'deploy', { configPort: 7331, port: 8444 }, (r) => {
  const w = r.calls.find((c) => c.cap === 'fs.write_text' && c.params.path.endsWith('config.yaml'));
  assert(w);
  assert(w.params.text.includes(synthetic.signing_key));
  assert(w.params.text.includes(synthetic.data_key));
  assert(w.params.text.includes(':8444'));
  assert(!r.dl.length);
  started(r, true);
});
test(
  'failed config write blocks launch',
  'deploy',
  { mode: 'portable', fresh: true, empty: true, badWrite: true },
  (r) => {
    assert.equal(r.starts.length, 0);
    assert.equal(r.body.lamp, 'err');
  },
);
test('shutdown with no state', 'shutdown', { empty: true, fresh: true }, idle);
test('lost config reuses saved keys', 'deploy', { absent: ['config.yaml'] }, (r) => {
  const w = r.calls.find((c) => c.cap === 'fs.write_text' && c.params.path.endsWith('config.yaml'));
  assert(w);
  assert(w.params.text.includes(synthetic.signing_key));
  assert(w.params.text.includes(synthetic.data_key));
  started(r, true);
});
test('fail closed on metadata error', 'deploy', { metaError: true }, (r) => {
  safe(r);
  assert.equal(r.body.lamp, 'err');
  assert.equal(r.starts.length, 0);
});
test(
  'missing keys and existing portable data',
  'deploy',
  { mode: 'portable', empty: true, absent: ['config.yaml'] },
  (r) => {
    assert.equal(r.body.lamp, 'err');
    assert.equal(r.starts.length, 0);
    assert(!r.calls.some((c) => c.cap === 'fs.write_text'));
  },
);
test(
  'stop before modifying live instance',
  'deploy',
  { open: true, configPort: 7070, port: 8181 },
  (r) => {
    safe(r);
    assert.equal(r.starts.length, 0);
    assert.notEqual(r.body.lamp, 'ok');
  },
);
test(
  'startup PG timeout retains handle',
  'autostart',
  { mode: 'portable', pgDelay: 100, follow: 'true' },
  (r) => {
    assert.equal(r.starts.length, 1);
    assert(r.kv._state.pgproc?.handle);
    assert.notEqual(r.body.lamp, 'ok');
  },
);
test(
  'already running despite no tracked handle',
  'deploy',
  { open: true, saved: { proc: null } },
  (r) => {
    safe(r);
    idle(r);
    assert(!r.kv._state.proc);
  },
);
test(
  'missing portable package only',
  'deploy',
  { mode: 'portable', absent: ['postgres.exe', 'initdb.exe'] },
  (r) => {
    assert.deepEqual(r.dl, ['pg.jar']);
    assert(!r.calls.some((c) => c.key === 'w_pg'));
    started(r, true, 2);
  },
);
test(
  'preserve active PG on deploy',
  'deploy',
  { mode: 'portable', pg: true, follow: 'true', saved: { pgproc: { handle: 'prior' } } },
  (r) => {
    safe(r);
    started(r, false, 1);
    assert.equal(r.kv._state.pgproc.handle, 'prior');
  },
);
test(
  'custom config without saved secrets is kept',
  'deploy',
  { yaml: 'http:\n  address: 127.0.0.1:8080\n# hand-edited configuration\n' },
  (r) => {
    safe(r);
    assert.equal(r.body.lamp, 'err');
    assert.equal(r.starts.length, 0);
  },
);
test('check enabled after native bool', 'autostart', { follow: true }, (r) => {
  safe(r);
  started(r, false);
});
test(
  'stale state cannot override checkbox',
  'start',
  { follow: 'true', saved: { follow_app: false } },
  (r) => started(r, false),
);
test('inspect directory without starting service', 'state', { follow: 'true', mode: 'portable' }, (r) => {
  idle(r);
  safe(r);
  assert(r.body.enabled.start);
  assert(!r.body.enabled.stop);
});
// ---------------- 0.4.3：检测与更新 teldrive 版本 ----------------
test('check finds a newer release without touching the disk', 'check_update', {}, (r) => {
  assert.equal(r.body.values.cur_version, '2.0.14', 'version must come from the exe');
  assert.equal(r.body.values.latest_version, '9.9.9');
  assert.equal(r.body.lamp, 'ok');
  assert(r.body.enabled.update, 'a verified package may be installed');
  assert.equal(r.kv._state.version, '2.0.14');
  assert.equal(r.kv._state.upd.trusted, true);
  assert.equal(r.kv._state.upd.checked_unix, 0, 'no now, no fake timestamp');
  for (const cap of ['http.download', 'fs.mkdir', 'fs.remove', 'fs.copy', 'fs.write_text'])
    assert(!r.calls.some((c) => c.cap === cap), 'check must not write: ' + cap);
});
test('check says "not deployed" instead of probing a missing exe', 'check_update', { empty: true }, (r) => {
  assert.equal(r.body.lamp, 'err');
  assert(!r.calls.some((c) => c.cap === 'proc.run'));
  assert(!r.calls.some((c) => c.cap === 'http.download'));
});
test('check degrades to a warning when the checksum file is unreachable', 'check_update', { sumsFail: true }, (r) => {
  assert.equal(r.body.lamp, 'warn');
  assert(!r.body.status.includes('{1}'), 'placeholder left in: ' + r.body.status);
  assert.equal(r.body.enabled.update, false);
});
test(
  'upgrade stops a leftover instance by verified pid',
  'update',
  { follow: 'true', open: true, saved: { proc: { pid: 4242 } } },
  (r) => {
    started(r, false);
    assert.equal(r.starts.length, 1);
    assert(
      r.calls.some((c) => c.cap === 'proc.run' && JSON.stringify(c.params).includes('taskkill')),
      'the pid must be verified before killing',
    );
    assert(r.kv._state.proc.pid > 0, 'new pid kept');
    assert(r.kv._state.proc.handle, 'new handle kept');
  },
);
test(
  'upgrade refuses when the recorded pid is not our exe',
  'update',
  { follow: 'true', open: true, killSkip: true, saved: { proc: { pid: 4242 } } },
  (r) => {
    assert.equal(r.body.lamp, 'err');
    assert.equal(r.starts.length, 0);
    assert(
      !r.calls.some((c) => c.cap === 'fs.copy' && c.params.from.endsWith('teldrive.new.exe')),
      'the exe must not be replaced',
    );
  },
);
test('refresh with now detects a newer version on every page', 'state', { now: 1700000000 }, (r) => {
  assert(r.calls.some((c) => c.cap === 'http.text' && c.params.url.includes('api.github.com')));
  assert(
    r.calls.some((c) => c.cap === 'http.text' && c.params.url.endsWith('teldrive_checksums.txt')),
    'the checksum must be verified before trusting the release',
  );
  assert.equal(r.kv._state.version, '2.0.14');
  assert.equal(r.kv._state.upd.latest, '9.9.9');
  assert.equal(r.kv._state.upd.trusted, true);
  assert.equal(r.kv._state.upd.checked_unix, 1700000000);
  const check = r.body.checks.find((c) => c.label.includes('版本'));
  assert(check, 'version check missing');
  assert.equal(check.ok, false);
  assert(check.value.includes('9.9.9'));
  assert(!r.body.toast, 'the automatic check must stay silent');
});
test(
  'refresh within a day does not ask upstream again',
  'state',
  {
    now: 1700003600,
    saved: {
      version: '2.0.14',
      upd: { latest: '2.0.14', trusted: false, checked_at: '2023-11-14T22:13:20', checked_unix: 1700000000 },
    },
  },
  (r) => {
    assert(!r.calls.some((c) => c.cap === 'http.text'), 'no request within 24h');
    assert(!r.calls.some((c) => c.cap === 'proc.run'));
  },
);
test('a failed automatic check backs off for an hour', 'state', { now: 1700000000, apiFail: true }, (r) => {
  assert.notEqual(r.body.lamp, 'err');
  assert(!r.body.toast);
  assert.equal(r.kv._state.upd.err_unix, 1700000000);
});
test(
  'a failed automatic check is not retried within the hour',
  'state',
  { now: 1700000060, saved: { upd: { err_unix: 1700000000 } } },
  (r) => {
    assert(!r.calls.some((c) => c.cap === 'http.text'));
  },
);
test(
  'pid-verified stop with a full rollback stays inside the round budget',
  'update',
  { follow: 'true', open: true, rollback: true, saved: { proc: { pid: 4242 } } },
  (r) => {
    // 宿主的 request 预算就是 16 轮：最坏路径（pid 核验停服 + 完整回滚）也不能超。
    assert(r.round <= 16, 'took ' + r.round + ' rounds');
    assert.equal(r.starts.length, 2, 'upgrade start + rollback start');
    assert.equal(r.body.lamp, 'err');
    assert(r.kv._state.proc.handle, 'rolled-back handle kept');
    assert(r.kv._state.proc.pid > 0, 'rolled-back pid kept');
  },
);
// ---------------- 0.4.3：「停止」必须真的停掉服务，停不掉就如实说 ----------------
// 现场：kv 里 proc/pgproc 是 null，端口 8080 却被本插件自己起的 teldrive 占着。
// 旧逻辑在这里直接报「找不到该进程的句柄」，进程纹丝不动。
test(
  'stop with a null handle falls back to the verified path stop',
  'stop',
  { open: true, saved: { proc: null, pgproc: null } },
  (r) => {
    assert.equal(r.body.lamp, 'ok');
    assert.equal(r.body.enabled.stop, false);
    assert.equal(r.kv._state.proc, null, 'the dead handle must be cleared');
    assert.equal(r.kv._state.pgproc, null);
    assert(
      r.calls.some((c) => c.cap === 'proc.run' && JSON.stringify(c.params).includes('taskkill')),
      'the fallback must verify the exe path before killing',
    );
    assert(
      !r.calls.some((c) => c.cap === 'proc.stop'),
      'no empty handle may be handed to the host',
    );
    assert(r.round <= 6, 'stop must stay inside 6 rounds, took ' + r.round);
  },
);
test(
  'stop with a live handle never runs the fallback',
  'stop',
  { open: true, owned: true, saved: { proc: { handle: 'teldrive#1', pid: 6260 } } },
  (r) => {
    assert.equal(r.body.lamp, 'ok');
    assert.equal(r.body.enabled.stop, false);
    assert(
      !r.calls.some((c) => c.cap === 'proc.run' && JSON.stringify(c.params).includes('taskkill')),
      'a working handle must not spawn PowerShell',
    );
    assert.equal(r.kv._state.proc, null);
  },
);
test(
  'stop falls back when the handle is stale after a host restart',
  'stop',
  { open: true, staleHandle: true, saved: { proc: { handle: 'teldrive#1', pid: 6260 } } },
  (r) => {
    assert.equal(r.body.lamp, 'ok', r.body.status);
    assert(
      r.calls.some((c) => c.cap === 'proc.run' && JSON.stringify(c.params).includes('taskkill')),
      'a stale handle must fall back to the path check',
    );
    assert.equal(r.kv._state.proc, null);
  },
);
test(
  'stop falls back when the handle lookup errors',
  'stop',
  { open: true, stopError: true, saved: { proc: { handle: 'teldrive#1', pid: 6260 } } },
  (r) => {
    assert.equal(r.body.lamp, 'ok', r.body.status);
    assert(
      r.calls.some((c) => c.cap === 'proc.run' && JSON.stringify(c.params).includes('taskkill')),
      'an erroring handle must fall back too',
    );
  },
);
test(
  'stop never claims success while an external process holds the port',
  'stop',
  { open: true, killSkip: true, saved: { proc: null, pgproc: null } },
  (r) => {
    assert.equal(r.body.lamp, 'err', 'must not pretend the service stopped');
    assert.equal(r.body.toast.level, 'err');
    assert.equal(r.body.enabled.stop, true, 'the button must stay usable');
    assert(
      r.calls.filter((c) => c.cap === 'net.port_open' && c.params.port === 8080).length >= 2,
      'the port must be re-probed once before giving up',
    );
  },
);
test('stop on an already stopped service is idempotent', 'stop', { saved: { proc: null } }, (r) => {
  assert.equal(r.body.lamp, 'ok');
  assert.equal(r.body.enabled.stop, false);
  assert.equal(r.kv._state.proc, null);
});
test('stop without a deployment root asks for a path', 'stop', { empty: true, fresh: true }, (r) => {
  assert.equal(r.body.lamp, 'err');
  assert(
    !r.calls.some((c) => c.cap === 'proc.run' || c.cap === 'proc.stop'),
    'nothing may be touched without a root',
  );
});
test(
  'stop still stops a portable database that has no handle',
  'stop',
  { mode: 'portable', open: true, owned: true, pg: true, saved: { proc: { handle: 'teldrive#1', pid: 6260 }, pgproc: null } },
  (r) => {
    // 场景 A：便携库没有句柄。只停 teldrive 就报「已停止」会把 postgres.exe 漏掉。
    const scripts = r.calls
      .filter((c) => c.cap === 'proc.run')
      .map((c) => JSON.stringify(c.params));
    const pgScript = scripts.find((s) => s.includes('PG='));
    assert(pgScript, 'the portable database must be stopped by the fallback');
    assert(!pgScript.includes('TD='), 'teldrive was already stopped by its handle');
    assert.equal(r.body.lamp, 'ok', r.body.status);
    assert.equal(r.kv._state.pgproc, null, 'the dead pgproc entry must be cleared');
    // 顺序：先交给宿主停 teldrive，再发兜底脚本停库。
    const iStop = r.calls.findIndex((c) => c.cap === 'proc.stop');
    const iRun = r.calls.findIndex((c) => c.cap === 'proc.run');
    assert(iStop >= 0 && iRun > iStop, 'teldrive must be stopped first: ' + r.log.join(' '));
    assert(r.round <= 6, 'stop must stay inside 6 rounds, took ' + r.round);
  },
);
test(
  'stop with only a database handle still stops teldrive',
  'stop',
  { mode: 'portable', open: true, ownedPg: true, pg: true, saved: { proc: null, pgproc: { handle: 'pg#1', pid: 5764 } } },
  (r) => {
    // 场景 B：proc 是 null、pgproc 非空。旧逻辑先单独停库、再看 8080 仍开，
    // 于是原样复现「找不到该进程的句柄」。
    assert.equal(r.body.lamp, 'ok', r.body.status);
    const scripts = r.calls
      .filter((c) => c.cap === 'proc.run')
      .map((c) => JSON.stringify(c.params));
    const both = scripts.find((s) => s.includes('TD=') && s.includes('PG='));
    assert(both, 'one script must stop teldrive first and the database second');
    assert(
      !r.calls.some((c) => c.cap === 'proc.stop'),
      'no lone database stop may run while teldrive has no handle',
    );
    assert.equal(r.kv._state.proc, null);
    assert.equal(r.kv._state.pgproc, null);
  },
);
test(
  'stop keeps the portable database out of it with an external database',
  'stop',
  { mode: 'existing', open: true, staleHandle: true, saved: { proc: { handle: 'teldrive#1', pid: 6260 } } },
  (r) => {
    assert.equal(r.body.lamp, 'ok', r.body.status);
    const scripts = r.calls
      .filter((c) => c.cap === 'proc.run')
      .map((c) => JSON.stringify(c.params));
    assert(
      scripts.some((s) => s.includes('TD=')),
      'teldrive must still be stopped',
    );
    assert(
      !scripts.some((s) => s.includes('PG=')),
      'an external database is not ours to stop',
    );
  },
);
test(
  'the worst case stop path takes six rounds and still succeeds',
  'stop',
  { open: true, staleHandle: true, portLag: 1, saved: { proc: { handle: 'teldrive#1', pid: 6260 } } },
  (r) => {
    // 旧句柄失效 + 回退兜底脚本 + 端口滞后触发 1 次重试 = 6 轮。
    assert.equal(r.round, 6, 'the worst path is 6 rounds, took ' + r.round);
    assert.equal(r.body.lamp, 'ok', r.body.status);
    assert.equal(r.kv._state.proc, null);
  },
);
test(
  'proxy change restarts through the verified path stop when the handle is gone',
  'proxy_apply',
  { follow: 'true', open: true, saved: { proc: null }, form: { proxy: 'socks5://127.0.0.1:1080' } },
  (r) => {
    started(r, false);
    assert(
      r.calls.some((c) => c.cap === 'proc.run' && JSON.stringify(c.params).includes('taskkill')),
      'the fallback must stop the old instance before restarting',
    );
  },
);
test(
  'proxy change restarts after a stale handle',
  'proxy_apply',
  {
    follow: 'true',
    open: true,
    owned: true,
    staleHandle: true,
    form: { proxy: 'socks5://127.0.0.1:1080' },
  },
  (r) => {
    started(r, false);
    assert(
      r.calls.some((c) => c.cap === 'proc.run' && JSON.stringify(c.params).includes('taskkill')),
      'a stale handle must fall back to the path check',
    );
    assert(r.round <= 16, 'took ' + r.round + ' rounds');
  },
);
test(
  'proxy change refuses to restart while an external process holds the port',
  'proxy_apply',
  { follow: 'true', open: true, killSkip: true, saved: { proc: null }, form: { proxy: 'socks5://127.0.0.1:1080' } },
  (r) => {
    assert.equal(r.body.lamp, 'err', 'must not pretend the new proxy took effect');
    assert.equal(r.starts.length, 0);
  },
);
// ---------------- 0.4.3：停止态 + 便携库升级必须先临时起库 ----------------
// 现场：点「停止」会把便携 PostgreSQL 一起停掉；这时点「升级 teldrive」，旧逻辑
// 直接起新版 exe 做健康检查，新版连不上 5432 立刻退出并回滚，同时没有任何提示。
function pgStarts(r) {
  return r.starts.filter((p) => p.program.endsWith('postgres.exe'));
}
function tdStarts(r) {
  return r.starts.filter((p) => p.program.endsWith('teldrive.exe'));
}
test(
  'upgrade stopped portable starts and stops temp pg',
  'update',
  { mode: 'portable', follow: 'true', saved: { proc: null, pgproc: null, version: '2.0.14' } },
  (r) => {
    assert.equal(r.body.lamp, 'ok', r.body.status);
    assert(r.round <= 16, 'took ' + r.round + ' rounds');
    // 临时库起过一次，且是 keep_on_exit=false（只给健康检查用）。
    assert.equal(pgStarts(r).length, 1, 'the temp database must start once');
    assert.equal(pgStarts(r)[0].keep_on_exit, false);
    // 库端口等到通了才起新版 teldrive。
    assert(
      r.calls.some((c) => c.cap === 'proc.run' && JSON.stringify(c.params).includes('PG_READY')),
      'the database port must be awaited',
    );
    // 收尾：teldrive 与临时库都被停掉，版本更新到 9.9.9。
    assert.equal(r.kv._state.proc, null, 'the service must stay stopped');
    assert.equal(r.kv._state.pgproc, null, 'the temp database must be stopped');
    assert.equal(r.kv._state.version, '9.9.9');
    // 升级成功要清掉 bin 里那两个大文件，别永久留 ~180 MB。
    const removed = r.calls.filter((c) => c.cap === 'fs.remove').map((c) => c.params.path);
    assert(
      removed.some((p) => p.endsWith('teldrive.new.exe')),
      'the staged exe must be removed: ' + removed,
    );
    assert(
      removed.some((p) => p.endsWith('teldrive.exe.bak')),
      'the backup must be removed: ' + removed,
    );
  },
);
test(
  'upgrade stopped portable rollback cleans temp pg and shows toast',
  'update',
  {
    mode: 'portable',
    follow: 'true',
    rollback: true,
    saved: { proc: null, pgproc: null, version: '2.0.14', upd: { latest: '9.9.9', trusted: true } },
  },
  (r) => {
    assert.equal(r.body.lamp, 'err', 'a failed health check must not report success');
    assert(r.round <= 16, 'took ' + r.round + ' rounds');
    // 回滚必须真的告诉用户：红色 toast + 说明。
    assert.equal(r.body.toast?.level, 'err', 'the rollback must raise a toast');
    assert(r.body.toast.message.length > 0);
    // 临时库不许泄漏。
    assert.equal(pgStarts(r).length, 1, 'the temp database must have started once');
    assert.equal(r.kv._state.pgproc, null, 'the temp database must be stopped on rollback');
    // 版本号回填升级前那个，latest 才是新版。
    assert.equal(r.body.values.cur_version, '2.0.14', 'a rollback must not claim the new version');
    assert.equal(r.body.values.deployed_version, '2.0.14');
    assert.equal(r.body.values.latest_version, '9.9.9');
    assert.equal(r.kv._state.version, '2.0.14');
    // 检查结果要留着，升级按钮不能被置灰。
    assert.equal(r.kv._state.upd?.trusted, true, 'the check result must be kept');
    assert.equal(r.body.enabled.update, true, 'the upgrade must stay retryable');
  },
);
test(
  'upgrade stopped portable rolls back when the temp pg never opens its port',
  'update',
  {
    mode: 'portable',
    follow: 'true',
    pgWaitFails: true,
    saved: { proc: null, pgproc: null, version: '2.0.14' },
  },
  (r) => {
    assert.equal(r.body.lamp, 'err');
    assert(r.round <= 16, 'took ' + r.round + ' rounds');
    assert.equal(r.body.toast?.level, 'err');
    // 库端口一直不通：新版 teldrive 一次都不该起。
    assert.equal(tdStarts(r).length, 0, 'no point starting teldrive against a closed database');
    assert.equal(r.kv._state.pgproc, null, 'the started database must be stopped');
    assert.equal(r.kv._state.version, '2.0.14');
  },
);
test(
  'upgrade reports the host error when the pg wait is killed by the timeout',
  'update',
  {
    mode: 'portable',
    follow: 'true',
    pgWaitError: true,
    saved: { proc: null, pgproc: null, version: '2.0.14' },
  },
  (r) => {
    assert.equal(r.body.lamp, 'err');
    assert(r.round <= 16, 'took ' + r.round + ' rounds');
    assert.equal(r.body.toast?.level, 'err');
    // 宿主超时杀掉 proc.run 时只有 `_error`：原因必须带上它，不能是空串。
    assert(r.body.toast.message.includes('timed out'), 'the host error must be the reason: ' + r.body.status);
    assert(!r.body.status.includes('{0}'), 'no placeholder may be left: ' + r.body.status);
    assert.equal(tdStarts(r).length, 0, 'no point starting teldrive without a database');
    assert.equal(r.kv._state.pgproc, null, 'the started database must be stopped');
    assert.equal(r.kv._state.version, '2.0.14');
  },
);
test(
  'upgrade running portable reuses the open database',
  'update',
  { mode: 'portable', follow: 'true', open: true, owned: true, pg: true },
  (r) => {
    assert.equal(r.body.lamp, 'ok', r.body.status);
    assert.equal(pgStarts(r).length, 0, 'an open database must be reused');
    assert(r.round <= 16, 'took ' + r.round + ' rounds');
  },
);
test(
  'upgrade keeps the temp pg handle when it cannot be stopped',
  'update',
  {
    mode: 'portable',
    follow: 'true',
    pgStopStuck: true,
    saved: { proc: null, pgproc: null, version: '2.0.14' },
  },
  (r) => {
    assert(r.round <= 16, 'took ' + r.round + ' rounds');
    // 停不掉的临时库不能被悄悄忘掉：句柄留在 pgproc，用户点「停止」还收得掉。
    assert(r.kv._state.pgproc?.handle, 'the live database handle must be kept');
    assert.notEqual(r.body.lamp, 'ok', 'must not claim a clean upgrade');
  },
);
test(
  'upgrade rollback keeps the temp database running for the old version',
  'update',
  {
    mode: 'portable',
    follow: 'true',
    open: true,
    rollback: true,
    saved: { proc: { pid: 4242 }, pgproc: null, version: '2.0.14' },
  },
  (r) => {
    // 最坏路径：pid 核验停服 + 临时起库 + 回滚。
    assert(r.round <= 16, 'took ' + r.round + ' rounds');
    assert(
      r.calls.some((c) => c.cap === 'proc.run' && JSON.stringify(c.params).includes('taskkill')),
      'the pid must be verified before killing',
    );
    assert.equal(r.body.toast?.level, 'err');
    assert.equal(r.body.values.cur_version, '2.0.14');
    // 升级前服务在跑、只是库端口探测没通：临时补起的库是回滚后拉起旧版 teldrive 的
    // 唯一依靠，回滚期间绝不能停掉它。
    assert.equal(pgStarts(r).length, 1, 'the temp database must have started once');
    assert(
      !r.calls.some((c) => c.cap === 'proc.stop' && String(c.params.handle).startsWith('pg')),
      'the database must stay up for the rolled-back old version',
    );
    // 旧版被重新拉起（新版一次 + 回滚重启旧版一次），句柄与 pid 写回 proc。
    assert.equal(tdStarts(r).length, 2, 'the old version must be restarted after rollback');
    assert(r.kv._state.proc?.handle, 'the restarted old process must keep its handle');
    assert(r.kv._state.proc.pid > 0, 'the restarted old process must keep its pid');
    // 临时库的句柄与 pid 写回 pgproc，之后点「停止」还收得掉它。
    assert(
      String(r.kv._state.pgproc?.handle || '').startsWith('pg#'),
      'the live database handle must be kept',
    );
    assert(r.kv._state.pgproc.pid > 0, 'the live database pid must be kept');
  },
);
// ---------------- 0.5.0：Linux 全链路端到端 ----------------
test(
  'linux clean portable deploy uses posix scripts, tar.gz and chmod +x',
  'deploy',
  { linux: true, empty: true, fresh: true, mode: 'portable', follow: 'true' },
  (r) => {
    assert.deepEqual(r.dl.sort(), ['pg.jar', 'rclone.zip', 'teldrive.tar.gz']);
    assert(r.calls.every((c) => c.params?.program !== 'powershell.exe'));
    assert(r.calls.some((c) => c.cap === 'proc.run' && c.params.program === 'sh' && JSON.stringify(c.params.args).includes('tar -xzf')));
    assert(r.calls.some((c) => c.cap === 'proc.run' && c.params.program === 'tar' && JSON.stringify(c.params.args).includes('postgres-linux-x86_64.txz')));
    assert(r.calls.some((c) => c.cap === 'proc.run' && c.params.program === 'chmod' && c.params.args[0] === '+x'));
    assert.equal(r.starts.length, 2);
    assert(r.starts[0].program.endsWith('/pg/pgsql/bin/postgres'));
    assert(r.starts[1].program.endsWith('/bin/teldrive'));
    assert.equal(r.body.lamp, 'ok', r.body.status);
    assert(r.round <= 16, 'took ' + r.round + ' rounds');
  },
);
test(
  'linux stop with null handle verifies /proc exe via sh',
  'stop',
  { linux: true, mode: 'portable', open: true, pg: true, saved: { proc: null, pgproc: null } },
  (r) => {
    assert.equal(r.body.lamp, 'ok', r.body.status);
    assert(r.calls.every((c) => c.params?.program !== 'powershell.exe'));
    const fb = r.calls.find((c) => c.cap === 'proc.run' && c.params.program === 'sh');
    assert(fb, 'linux fallback must use sh');
    assert(fb.params.args[1].includes('/proc/$TPID/exe'));
    assert(fb.params.args[1].includes('/pg/pgsql/bin/pg_ctl'));
    assert.equal(r.kv._state.proc, null);
    assert.equal(r.kv._state.pgproc, null);
    assert(r.round <= 6, 'took ' + r.round + ' rounds');
  },
);
test(
  'linux upgrade stopped portable unpacks tar.gz and chmods binary',
  'update',
  { linux: true, mode: 'portable', follow: 'true', saved: { proc: null, pgproc: null, version: '2.0.14' } },
  (r) => {
    assert.equal(r.body.lamp, 'ok', r.body.status);
    assert(r.round <= 16, 'took ' + r.round + ' rounds');
    assert(r.calls.every((c) => c.params?.program !== 'powershell.exe'));
    assert(r.calls.some((c) => c.cap === 'http.download' && c.params.url.endsWith('-linux-amd64.tar.gz')));
    assert(r.calls.some((c) => c.cap === 'proc.run' && c.params.program === 'chmod'));
    assert.equal(r.kv._state.version, '9.9.9');
    const removed = r.calls.filter((c) => c.cap === 'fs.remove').map((c) => c.params.path);
    assert(removed.some((p) => p.endsWith('/bin/teldrive.new')));
    assert(removed.some((p) => p.endsWith('/bin/teldrive.bak')));
  },
);
test(
  'linux mount accepts posix path without cmount tag',
  'mount',
  { linux: true, form: { drive: '/mnt/teldrive/' } },
  (r) => {
    assert.equal(r.body.lamp, 'ok', r.body.status);
    const m = r.calls.find((c) => c.cap === 'rclone.call' && c.params.method === 'mount/mount');
    assert(m, 'mount/mount must be called');
    assert.equal(m.params.params.mountPoint, '/mnt/teldrive');
    assert(!('volname' in m.params.params), 'linux mount should not require windows volname');
    assert.equal(r.kv._state.mount, '/mnt/teldrive');
  },
);
console.log({ passed, failures });
process.exitCode = failures ? 1 : 0;
