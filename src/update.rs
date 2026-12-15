//! 就地升级 teldrive：只换 `bin\teldrive.exe`，不碰数据库、config.yaml、session、bot token。
//!
//! 顺序是「下载 → 校验 → 备份 → 停服务 → 覆盖 → 用原参数重启 → 健康检查」，任何一步失败都
//! 把备份的 exe 放回去再按原状态处理。三条硬规矩：
//!
//! 1. 校验文件拿不到、或者 zip 的哈希和校验文件里那一行不一致，就什么都不装。
//! 2. 只停本插件这次运行里确实持有句柄的进程。端口有人监听却没有句柄，说明那是别人起的
//!    teldrive，直接拒绝并让用户手动停，绝不按历史 pid 去 taskkill（pid 会被系统复用）。
//! 3. 每一步都把同一个不可变的 [`Plan`] 原样带下去。宿主的 need↔provided 轮数有上限，
//!    升级全程控制在 12 轮以内，所以健康检查用一次 `proc.run` 做有界轮询，而不是每轮一次
//!    HTTP 请求。

use serde_json::{json, Value};

use crate::deploy::TELDRIVE_VER;
use crate::i18n::{f, t};
use crate::paths::Paths;
use crate::proto::*;

/// 官方 release 的最新版信息。只有这个仓库的资产会被认。
pub(crate) const API: &str = "https://api.github.com/repos/tgdrive/teldrive/releases/latest";
/// 官方随包发布的校验文件；没有它就拒绝安装。
pub(crate) const SUMS_ASSET: &str = "teldrive_checksums.txt";
/// 压缩包下载上限。
pub(crate) const MAX_ZIP: u64 = 100 * 1024 * 1024;
/// 健康检查整段预算：进程刚起来要几十秒才监听端口，这里一次给足。
pub(crate) const HEALTH_TIMEOUT_MS: u64 = 120_000;
/// 自动检测的间隔：打开面板时，距离上次检查超过一天才再问一次上游。
pub(crate) const AUTO_CHECK_INTERVAL_SECS: u64 = 24 * 60 * 60;
/// 自动检测失败后的退避：断网时不该每开一次面板就陪它超时两秒。
pub(crate) const AUTO_CHECK_BACKOFF_SECS: u64 = 60 * 60;
/// 探测本机 `teldrive.exe version` 的超时。实测输出稳定在 50ms 内，8 秒是余量。
pub(crate) const VERSION_TIMEOUT_MS: u64 = 8000;
/// 自动检测里的预算：面板刷新不该被一个卡住的 exe 拖满 8 秒，探不到就退回 kv。
pub(crate) const AUTO_VERSION_TIMEOUT_MS: u64 = 4000;

pub(crate) struct Rel {
    pub ver: String,
    pub zip: String,
    pub zip_url: String,
    pub sums_url: String,
    /// release 页面地址：面板上「发现新版」时告诉用户发布说明在哪。
    pub html: String,
}

/// 升级过程中所有需要跨轮保存的东西。不可变：每轮从 state 读出来、原样写回去。
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Plan {
    pub ver: String,
    pub zip: String,
    pub zip_url: String,
    pub zip_path: String,
    pub sums_url: String,
    /// 校验文件里给这个 zip 的 sha256
    pub sha: String,
    pub unpack: String,
    pub found: String,
    pub stage: String,
    pub bak: String,
    /// 解包出来的那个 exe 的 sha256
    pub source_sha: String,
    /// 复制到暂存位之后重新算的 sha256（必须等于 source_sha）
    pub stage_sha: String,
    /// 备份文件 plan.bak 的 sha256；回滚把 exe 换回来时拿它核对
    pub backup_sha: String,
    pub machine: String,
    pub arch: String,
    pub was_running: bool,
    pub owned: bool,
    pub handle: String,
    pub new_handle: String,
    /// 升级后新进程的 pid。宿主重启后句柄全失效，只有它能停掉这个进程。
    pub new_pid: u64,
    /// 升级前盘上真实的版本（`ver` 步探测出来的）。回滚后 `cur_version` /
    /// `deployed_version` 必须回填它，不能拿新版本号冒充「当前版本」。
    pub old_ver: String,
    /// 升级前便携数据库的端口是否已经通。非便携模式恒为 `true`。
    pub pg_open: bool,
    /// 为了给新版做健康检查而**临时**拉起的便携 `postgres.exe` 句柄。
    /// 升级完成或回滚时必须一并停掉，绝不留下孤儿 postgres。
    pub temp_pg_handle: String,
    /// 上面那个临时库的 pid（`proc.start` 给的）。写回 `pgproc` 时跟句柄一起写，
    /// 与 `svc.rs` 的 `pgproc` 结构对齐：宿主重启后只剩 pid 能停掉这个进程。
    pub temp_pg_pid: u64,
    /// 上面那个临时库最后没能停掉。收尾时把句柄写回 `pgproc`，用户点「停止」
    /// 还能收掉它（此时 teldrive 已经是停的，不能把它的句柄写进 `proc`）。
    pub temp_pg_left: bool,
}

impl Plan {
    fn to_value(&self) -> Value {
        json!({
            "ver": self.ver,
            "zip": self.zip,
            "zip_url": self.zip_url,
            "zip_path": self.zip_path,
            "sums_url": self.sums_url,
            "sha": self.sha,
            "unpack": self.unpack,
            "found": self.found,
            "stage": self.stage,
            "bak": self.bak,
            "source_sha": self.source_sha,
            "stage_sha": self.stage_sha,
            "backup_sha": self.backup_sha,
            "machine": self.machine,
            "arch": self.arch,
            "was_running": self.was_running,
            "owned": self.owned,
            "handle": self.handle,
            "new_handle": self.new_handle,
            "new_pid": self.new_pid,
            "old_ver": self.old_ver,
            "pg_open": self.pg_open,
            "temp_pg_handle": self.temp_pg_handle,
            "temp_pg_pid": self.temp_pg_pid,
            "temp_pg_left": self.temp_pg_left,
        })
    }

    fn of(v: &Value) -> Plan {
        Plan {
            ver: s(v.get("ver")),
            zip: s(v.get("zip")),
            zip_url: s(v.get("zip_url")),
            zip_path: s(v.get("zip_path")),
            sums_url: s(v.get("sums_url")),
            sha: s(v.get("sha")),
            unpack: s(v.get("unpack")),
            found: s(v.get("found")),
            stage: s(v.get("stage")),
            bak: s(v.get("bak")),
            source_sha: s(v.get("source_sha")),
            stage_sha: s(v.get("stage_sha")),
            backup_sha: s(v.get("backup_sha")),
            machine: s(v.get("machine")),
            arch: s(v.get("arch")),
            was_running: v
                .get("was_running")
                .and_then(|x| x.as_bool())
                .unwrap_or(false),
            owned: v.get("owned").and_then(|x| x.as_bool()).unwrap_or(false),
            handle: s(v.get("handle")),
            new_handle: s(v.get("new_handle")),
            new_pid: v.get("new_pid").and_then(|x| x.as_u64()).unwrap_or(0),
            old_ver: s(v.get("old_ver")),
            pg_open: v.get("pg_open").and_then(|x| x.as_bool()).unwrap_or(false),
            temp_pg_handle: s(v.get("temp_pg_handle")),
            temp_pg_pid: v.get("temp_pg_pid").and_then(|x| x.as_u64()).unwrap_or(0),
            temp_pg_left: v
                .get("temp_pg_left")
                .and_then(|x| x.as_bool())
                .unwrap_or(false),
        }
    }
}

fn state_at(step: &str, kv: &Value, plan: &Plan) -> Value {
    json!({ "step": step, "kv": kv, "plan": plan.to_value() })
}

// ---------------- release 解析 ----------------

pub(crate) fn arch_of(env: &Value) -> String {
    match s(env.get("arch")).to_ascii_lowercase().as_str() {
        "x86_64" | "amd64" => "amd64",
        "aarch64" | "arm64" => "arm64",
        "i686" | "x86" => "x86",
        "arm" => "arm",
        _ => "",
    }
    .to_string()
}

fn release_url(tag: &str, asset: &str) -> String {
    format!("https://github.com/tgdrive/teldrive/releases/download/{tag}/{asset}")
}

/// `None` = 这个 release 没有适合当前平台与架构的包。
pub(crate) fn parse_release(body: &Value, arch: &str, unix: bool) -> Result<Option<Rel>, String> {
    if body.get("tag_name").is_none() {
        return Err(t("upd.not_release"));
    }
    let tag = s(body.get("tag_name"));
    let ver = tag.trim_start_matches('v').to_string();
    if ver.is_empty() {
        return Err(t("upd.not_release"));
    }
    let suffixes: Vec<String> = if unix {
        vec![
            format!("-linux-{arch}.tar.gz"),
            format!("-linux-{arch}.tgz"),
            format!("-linux-{arch}.zip"),
        ]
    } else {
        vec![format!("-windows-{arch}.zip")]
    };
    let assets = body
        .get("assets")
        .and_then(|a| a.as_array())
        .cloned()
        .unwrap_or_default();
    let zip = suffixes.iter().find_map(|suffix| {
        assets.iter().find_map(|a| {
            let name = s(a.get("name"));
            if name.to_ascii_lowercase().ends_with(suffix) {
                Some(name)
            } else {
                None
            }
        })
    });
    let Some(zip) = zip else {
        return Ok(None);
    };
    // release 页面：GitHub 给了 html_url 就用它，没给就按 tag 拼一个。
    let html = {
        let given = s(body.get("html_url"));
        if given.is_empty() {
            format!("https://github.com/tgdrive/teldrive/releases/tag/{tag}")
        } else {
            given
        }
    };
    Ok(Some(Rel {
        zip_url: release_url(&tag, &zip),
        sums_url: release_url(&tag, SUMS_ASSET),
        ver,
        zip,
        html,
    }))
}

/// 校验文件是 `sha256sum` 的格式：`<64 位十六进制>  <文件名>`，文件名前可能多一个 `*`。
pub(crate) fn checksum_of(text: &str, name: &str) -> Option<String> {
    let want = name.trim().to_ascii_lowercase();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut it = line.split_whitespace();
        let hash = it.next().unwrap_or("");
        let file = it.next().unwrap_or("").trim_start_matches('*');
        if file.is_empty() || !is_sha256(hash) {
            continue;
        }
        let base = file.rsplit(['/', '\\']).next().unwrap_or(file);
        if base.to_ascii_lowercase() == want {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

fn is_sha256(v: &str) -> bool {
    v.len() == 64 && v.chars().all(|c| c.is_ascii_hexdigit())
}

/// 版本比较：按数字段比，缺段当 0，所以 `2.0.14` > `2.0.9`。
pub(crate) fn ver_gt(a: &str, b: &str) -> bool {
    let parse = |v: &str| -> Vec<u64> {
        v.split(['.', '-', '+'])
            .map(|x| x.trim().parse::<u64>().unwrap_or(0))
            .collect()
    };
    let (x, y) = (parse(a), parse(b));
    let n = x.len().max(y.len());
    for i in 0..n {
        let l = *x.get(i).unwrap_or(&0);
        let r = *y.get(i).unwrap_or(&0);
        if l != r {
            return l > r;
        }
    }
    false
}

pub(crate) fn cur_version(kv: &Value) -> String {
    let v = s(kv_state(kv).get("version"));
    if v.is_empty() {
        TELDRIVE_VER.to_string()
    } else {
        v
    }
}

// ---------------- 本机真实版本 ----------------

/// 从 `teldrive.exe version` 的输出里认出安装版本。
///
/// 上游的格式是两行（`teldrive 2.0.14` 加一行 commit），但 help 或包装脚本可能写成
/// `teldrive v2.0.19`、`Version: 2.0.19`。只认「至少两段纯数字」，所以 `dev`、
/// `unknown`、commit 哈希都不会被当成版本。
pub(crate) fn parse_teldrive_version(stdout: &str) -> Option<String> {
    fn version_in(line: &str) -> Option<String> {
        for raw in line.split(|c: char| {
            c.is_whitespace() || matches!(c, ',' | ';' | ':' | '(' | ')' | '[' | ']' | '/')
        }) {
            let token = raw.trim().trim_start_matches(['v', 'V', '=']);
            if is_version(&token) {
                return Some(token.to_string());
            }
        }
        None
    }
    let mut fallback = None;
    for line in stdout.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Some(ver) = version_in(line) else {
            continue;
        };
        let low = line.to_ascii_lowercase();
        // 优先认明确写了程序名或 version 的那一行，免得把日志里的别的版本号捡回来。
        if low.contains("teldrive") || low.starts_with("version") {
            return Some(ver);
        }
        if fallback.is_none() {
            fallback = Some(ver);
        }
    }
    fallback
}

/// 形如 `2.0.19`、`2.1`：至少两段、每段都是数字。`2`、`dev`、`abc1234` 都不算。
fn is_version(v: &str) -> bool {
    let parts: Vec<&str> = v.split('.').collect();
    parts.len() >= 2
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.len() <= 6 && p.chars().all(|c| c.is_ascii_digit()))
}

/// 问一次本机 exe 自己的版本。
///
/// 只看 `kv._state.version` 是不够的：用户可能换了 exe、复用了别的部署，或者上次
/// 升级中断，kv 里的号就会和盘上的 real thing 对不上。
pub(crate) fn probe_version_need(p: &Paths) -> Value {
    probe_version_timeout(p, VERSION_TIMEOUT_MS)
}

/// 同上，但带一个超时：自动检测用更短的预算，别让面板刷新陪它干等。
pub(crate) fn probe_version_timeout(p: &Paths, timeout_ms: u64) -> Value {
    need_item(
        "proc.run",
        "ver",
        json!({
            "program": p.teldrive_exe(),
            "args": ["version"],
            "timeout_ms": timeout_ms,
        }),
    )
}

/// 真实版本优先，探测不到才回退 kv 里记的，再不行用内置的默认版本。
pub(crate) fn detected_version(provided: &Value, key: &str, kv: &Value) -> String {
    let stdout = s(got(provided, key).get("stdout"));
    if let Some(v) = parse_teldrive_version(&stdout) {
        return v;
    }
    cur_version(kv)
}

/// 探测有没有拿到真实版本（而不是回退值）。自动检测只在拿到真实版本时回写 kv。
pub(crate) fn version_probed(provided: &Value, key: &str) -> bool {
    parse_teldrive_version(&s(got(provided, key).get("stdout"))).is_some()
}

/// 打开面板时该不该顺手查一次上游。
///
/// 三条门槛：开了开关、宿主给了时间、已部署。之后 24h 内查过就不再查；上次失败
/// （断网、超时）另记 `err_unix`，1h 内不重试 —— 否则每开一次面板都要陪它超时两秒。
pub(crate) fn auto_check_due(form: &Value, kv: &Value, now: u64) -> bool {
    if now == 0 || !fbool(form, "auto_check_update") {
        return false;
    }
    let st = kv_state(kv);
    if s(st.get("root")).is_empty() {
        return false;
    }
    let upd = st.get("upd").cloned().unwrap_or(Value::Null);
    let last = upd
        .get("checked_unix")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let err = upd.get("err_unix").and_then(|v| v.as_u64()).unwrap_or(0);
    if err > 0 && now.saturating_sub(err) < AUTO_CHECK_BACKOFF_SECS {
        return false;
    }
    if last > 0 && now.saturating_sub(last) < AUTO_CHECK_INTERVAL_SECS {
        return false;
    }
    true
}

/// 把一次检查的结果写进 `_state`：版本记真实值，`upd` 整块替换（旧字段一律作废）。
pub(crate) fn checked_op(kv: &Value, ver: Option<&str>, upd: Value) -> Value {
    let ver = ver.map(|v| v.to_string());
    state_op(kv, move |m| {
        if let Some(v) = ver {
            m.insert("version".to_string(), json!(v));
        }
        m.insert("upd".to_string(), upd);
    })
}

/// 检查失败（离线、超时、上游不是 release）时的写回：只记退避，不动版本与上次结果。
pub(crate) fn failed_op(kv: &Value, ver: Option<&str>, now: u64) -> Value {
    let ver = ver.map(|v| v.to_string());
    state_op(kv, move |m| {
        if let Some(v) = ver {
            m.insert("version".to_string(), json!(v));
        }
        let mut upd = m
            .get("upd")
            .and_then(|v| v.as_object())
            .cloned()
            .unwrap_or_default();
        upd.insert("err_unix".to_string(), json!(now));
        m.insert("upd".to_string(), Value::Object(upd));
    })
}

fn paths_of(kv: &Value) -> Paths {
    let root = s(kv_state(kv).get("root"));
    Paths::new(&root)
}

fn port_of(kv: &Value) -> u16 {
    kv_state(kv)
        .get("port")
        .and_then(|v| v.as_u64())
        .filter(|n| *n > 0 && *n < 65_536)
        .map(|n| n as u16)
        .unwrap_or(8080)
}

/// kv 里记的 teldrive 进程 pid。句柄随宿主重启丢了之后，只有它能停掉残留进程；
/// 0 表示「记录里没有」，不能拿来当「是我们起的」的依据。
pub(crate) fn pid_in_kv(kv: &Value) -> u64 {
    kv_state(kv)
        .get("proc")
        .and_then(|p| p.get("pid"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0)
}

fn chmod_exec_need(key: &str, path: &str) -> Value {
    need_item(
        "proc.run",
        key,
        json!({
            "program": "chmod",
            "args": ["+x", path],
            "timeout_ms": 15000,
        }),
    )
}

/// 健康检查：一次 `proc.run` 里做有界轮询（最多 20 次，每次等 1.5 秒）。
///
/// 为什么放进一个能力调用里：宿主的 need↔provided 有轮数上限，按轮重试会把升级流程顶出上限；
/// 轮询脚本有明确次数上限，不会无限跑。
fn health_probe_need(p: &Paths, port: u16) -> Value {
    let url = format!("http://127.0.0.1:{port}/health/ready");
    if p.unix {
        let script = format!(
            "u='{url}'; i=0; while [ \"$i\" -lt 20 ]; do \
             if command -v curl >/dev/null 2>&1; then \
               out=$(curl -sS --max-time 4 -w '\\n%{{http_code}}' \"$u\" 2>/dev/null || printf '\\n000'); \
               code=$(printf '%s' \"$out\" | tail -n 1); \
               body=$(printf '%s' \"$out\" | sed '$d'); \
             elif command -v python3 >/dev/null 2>&1; then \
               out=$(python3 -c \"import urllib.request,urllib.error; \
                 \ntry:\n r=urllib.request.urlopen('$u',timeout=4); print(r.read().decode('utf-8','replace')); print(r.status)\n\
                 except urllib.error.HTTPError as e:\n print(''); print(e.code)\n\
                 except Exception:\n print(''); print('000')\" 2>/dev/null || printf '\\n000'); \
               code=$(printf '%s' \"$out\" | tail -n 1); \
               body=$(printf '%s' \"$out\" | sed '$d'); \
             else \
               if wget -q -T 4 -O - \"$u\" >/tmp/td_health 2>/dev/null; then code=200; body=$(cat /tmp/td_health); else code=000; body=''; fi; \
             fi; \
             if [ \"$code\" -ge 200 ] 2>/dev/null && [ \"$code\" -lt 300 ] 2>/dev/null; then \
               printf 'READY %s %s\\n' \"$code\" \"$body\"; exit 0; \
             fi; \
             printf 'WAIT %s\\n' \"$code\"; \
             sleep 1.5; i=$((i + 1)); \
             done; echo TIMEOUT; exit 1"
        );
        return need_item(
            "proc.run",
            "health",
            json!({
                "program": "sh",
                "args": ["-c", script],
                "timeout_ms": HEALTH_TIMEOUT_MS,
            }),
        );
    }
    let script = format!(
        "$u='{url}'; for($i=0;$i -lt 20;$i++){{ try {{ $r=Invoke-WebRequest -UseBasicParsing \
         -TimeoutSec 4 -Uri $u; if($r.StatusCode -ge 200 -and $r.StatusCode -lt 300){{ Write-Output \
         ('READY ' + $r.StatusCode + ' ' + $r.Content); exit 0 }} else {{ Write-Output ('WAIT ' + \
         $r.StatusCode) }} }} catch {{ $c='000'; try {{ if($_.Exception.Response){{ $c=[string][int]\
         $_.Exception.Response.StatusCode }} }} catch {{}}; Write-Output ('WAIT ' + $c) }}; \
         Start-Sleep -Milliseconds 1500 }}; Write-Output 'TIMEOUT'; exit 1"
    );
    need_item(
        "proc.run",
        "health",
        json!({
            "program": "powershell.exe",
            "args": ["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", script],
            "timeout_ms": HEALTH_TIMEOUT_MS,
        }),
    )
}

/// 升级（以及回滚）重启 teldrive 的 `proc.start`。
///
/// `keep` 跟随「随软件启停」：开关开着时新进程也要随 RCGUI 退出被收掉，
/// 否则升级一次就绕过了用户的设置。
fn start_need(p: &Paths, keep: bool) -> Value {
    need_item(
        "proc.start",
        "started",
        json!({
            "program": p.teldrive_exe(),
            "args": ["run", "--config", p.cfg],
            "cwd": p.root,
            "silent": true,
            "log": p.log_file,
            "keep_on_exit": keep,
        }),
    )
}

fn progress_body(cur: &str, latest: &str, status: String, lamp: &str) -> Value {
    // `deployed_version` 跟 `cur_version` 一起给：面板上「已部署版本」那一栏
    // 读的是它，缺了就会停在上一轮的值（升级失败后还显示新版本号）。
    json!({
        "status": status,
        "lamp": lamp,
        "values": {
            "cur_version": cur,
            "deployed_version": cur,
            "latest_version": latest,
        },
    })
}

// ---------------- 检查新版本 ----------------

pub fn on_check(id: u64, rq: &Rq) -> Value {
    let step = state_s(&rq.state, "step");
    let kv = kv_pick(rq);
    match step.as_str() {
        // 第一轮只问「上游是什么」。这里绝不能算 tmp：kv 还没回来，root 是空串，
        // `Paths::new("")` 拼出来就是相对路径 "tmp"，会把校验文件写到 RCGUI 的
        // 工作目录里（0.4.2 的 bug）。
        "" => need(
            id,
            json!({ "step": "api", "kv": kv }),
            vec![
                need_item("env.info", "env", json!({})),
                need_item("kv.get_all", "kv", json!({})),
                need_item(
                    "http.text",
                    "api",
                    json!({ "url": API, "timeout_ms": 15000 }),
                ),
            ],
        ),

        "api" => {
            // 没部署就没有「当前版本」可比，先拦住：后面探测一个不存在的 exe，
            // 报出来的错跟用户真正该做的事（先部署一次）没关系。
            let p = paths_of(&kv);
            if p.root.is_empty() {
                return fail(id, &t("upd.not_deployed"));
            }
            if let Some(e) = got_err(&rq.provided, "api") {
                return fail(id, &f(&t("upd.api_fail"), &[&e]));
            }
            let resp = got(&rq.provided, "api");
            let code = resp.get("status").and_then(|v| v.as_u64()).unwrap_or(0);
            if code != 200 {
                return fail(id, &f(&t("upd.api_http"), &[&code.to_string()]));
            }
            let parsed: Value = serde_json::from_str(&s(resp.get("body"))).unwrap_or(Value::Null);
            let env = got(&rq.provided, "env");
            let arch = arch_of(&env);
            let unix = p.unix
                || s(env.get("os")).eq_ignore_ascii_case("linux")
                || crate::paths::is_unix_path(&s(env.get("data_dir")));
            let cur = cur_version(&kv);
            let rel = match parse_release(&parsed, &arch, unix) {
                Ok(Some(r)) => r,
                Ok(None) => {
                    let latest = s(parsed.get("tag_name"))
                        .trim_start_matches('v')
                        .to_string();
                    return done_ops(
                        id,
                        Vec::new(),
                        with_enabled(
                            progress_body(
                                &cur,
                                &latest,
                                f(&t("upd.unsupported"), &[&latest, &arch]),
                                "warn",
                            ),
                            false,
                        ),
                    );
                }
                Err(e) => return fail(id, &e),
            };
            // 校验文件走 http.text 在内存里核对：不建 tmp、不下载到盘上，一个字节都不写。
            need(
                id,
                json!({ "step": "report", "kv": kv, "rel": {
                    "ver": rel.ver, "zip": rel.zip, "sums_url": rel.sums_url, "html": rel.html
                }}),
                vec![
                    need_item("fs.meta", "exe", json!({ "path": p.teldrive_exe() })),
                    probe_version_need(&p),
                    need_item(
                        "http.text",
                        "sums",
                        json!({ "url": rel.sums_url, "timeout_ms": 15000 }),
                    ),
                ],
            )
        }

        "report" => {
            let rel = rq.state.get("rel").cloned().unwrap_or(Value::Null);
            let latest = s(rel.get("ver"));
            let zip = s(rel.get("zip"));
            let html = s(rel.get("html"));
            if !file_ready(&rq.provided, "exe") {
                return fail(id, &t("upd.not_deployed"));
            }
            // 版本以本机 exe 自己报的为准：kv 里的号可能是上次升级中断留下的。
            let cur = detected_version(&rq.provided, "ver", &kv);
            let now = now_unix(&rq.now);
            let checked = now_local(&rq.now);
            let sums = got(&rq.provided, "sums");
            let sums_err = got_err(&rq.provided, "sums");
            let sums_code = sums.get("status").and_then(|v| v.as_u64()).unwrap_or(0);
            // 非 200 是「接口/网络没拿到」，不是「校验文件里没有这一行」，不能混为一谈。
            let sum = if sums_err.is_some() || sums_code != 200 {
                None
            } else {
                checksum_of(&s(sums.get("body")), &zip)
            };
            let trusted = sum.is_some();
            let sha = sum.unwrap_or_default();
            // 先判「有没有新版」再判「能不能装」：本机已经是最新时，校验文件即使取不到
            // 也不该弹「没有可信校验、不自动安装」—— 那是「装不了新版」，而这里根本没有新版。
            let newer = ver_gt(&latest, &cur);
            let can_update = newer && trusted;
            // 没有可装的包时不保留可信标记：升级按钮就该是灰的。
            let stored_sha = if can_update { sha } else { String::new() };
            let op = checked_op(
                &kv,
                Some(cur.as_str()),
                json!({
                    "latest": latest,
                    "trusted": can_update,
                    "sha256": stored_sha,
                    "checked_at": checked,
                    "checked_unix": now,
                    "release_url": html,
                }),
            );
            let (status, lamp, level) = if !newer {
                (f(&t("upd.up_to_date"), &[&cur]), "ok", "info")
            } else if !trusted {
                // 有新版本但拿不到可信校验：把真实原因（错误 / HTTP 码 / 缺行）填进 {1}。
                let why = match sums_err {
                    Some(e) => e,
                    None if sums_code != 200 => {
                        f(&t("upd.checksum_http"), &[&sums_code.to_string()])
                    }
                    None => f(&t("upd.no_checksum_line"), &[&zip]),
                };
                (f(&t("upd.no_checksum"), &[&latest, &why]), "warn", "warn")
            } else {
                (f(&t("upd.have_new"), &[&latest, &cur]), "ok", "info")
            };
            let mut body = json!({
                "status": &status,
                "lamp": lamp,
                "values": {
                    "cur_version": &cur,
                    "deployed_version": &cur,
                    "latest_version": &latest,
                },
                "toast": { "level": level, "message": &status },
            });
            if can_update {
                body["hints"] = json!({ "hint_upd": f(&t("upd.hint.trusted"), &[&latest]) });
            }
            done_ops(id, vec![op], with_enabled(body, can_update))
        }

        _ => fail(id, &t("action.unknown")),
    }
}

fn with_enabled(mut body: Value, can_update: bool) -> Value {
    body["enabled"] = json!({ "check_update": true, "update": can_update });
    body
}

/// 记录检查结果。`trusted` 为真才允许升级。
fn upd_op(kv: &Value, latest: &str, trusted: bool, sha: &str) -> Value {
    state_op(kv, |m| {
        m.insert(
            "upd".to_string(),
            json!({ "latest": latest, "trusted": trusted, "sha256": sha }),
        );
    })
}

// ---------------- 执行升级 ----------------

pub fn on_update(id: u64, rq: &Rq) -> Value {
    let step = state_s(&rq.state, "step");
    let kv = kv_pick(rq);
    let mut plan = Plan::of(rq.state.get("plan").unwrap_or(&Value::Null));
    let p = paths_of(&kv);
    // 表单每轮都由宿主原样带进来，所以重启用同一套 keep_on_exit 判定。
    let keep = !fbool(&rq.form, "follow_app");

    match step.as_str() {
        "" => {
            let cur = cur_version(&kv);
            plan.ver = cur.clone();
            // 先按 kv 里记的号记一份；`ver` 步探到盘上真实版本后再覆盖。
            plan.old_ver = cur.clone();
            need(
                id,
                state_at("api", &kv, &plan),
                vec![
                    need_item("env.info", "env", json!({})),
                    need_item("kv.get_all", "kv", json!({})),
                    need_item(
                        "http.text",
                        "api",
                        json!({ "url": API, "timeout_ms": 15000 }),
                    ),
                ],
            )
        }
        "api" => {
            let env = got(&rq.provided, "env");
            plan.arch = arch_of(&env);
            let unix = p.unix
                || s(env.get("os")).eq_ignore_ascii_case("linux")
                || crate::paths::is_unix_path(&s(env.get("data_dir")));
            let cur = cur_version(&kv);
            plan.ver = cur.clone();
            plan.old_ver = cur.clone();
            // 没部署过就没有 exe 可换，先去「部署」页装一次。
            if p.root.is_empty() {
                return fail(id, &t("upd.not_deployed"));
            }
            if let Some(e) = got_err(&rq.provided, "api") {
                return fail(id, &f(&t("upd.api_fail"), &[&e]));
            }
            let resp = got(&rq.provided, "api");
            let code = resp.get("status").and_then(|v| v.as_u64()).unwrap_or(0);
            if code != 200 {
                return fail(id, &f(&t("upd.api_http"), &[&code.to_string()]));
            }
            let body = s(resp.get("body"));
            let parsed: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
            let rel = match parse_release(&parsed, &plan.arch, unix) {
                Ok(Some(r)) => r,
                Ok(None) => {
                    let latest = s(parsed.get("tag_name"))
                        .trim_start_matches('v')
                        .to_string();
                    return done_ops(
                        id,
                        vec![upd_op(&kv, &latest, false, "")],
                        with_enabled(
                            progress_body(
                                &cur,
                                &latest,
                                f(&t("upd.unsupported"), &[&latest, &plan.arch]),
                                "warn",
                            ),
                            false,
                        ),
                    );
                }
                Err(e) => return fail(id, &e),
            };
            plan.zip = rel.zip.clone();
            plan.zip_url = rel.zip_url.clone();
            plan.sums_url = rel.sums_url.clone();
            plan.zip_path = p.join_path(&p.tmp, &rel.zip);
            plan.unpack = p.join_path(&p.tmp, "unpack");
            plan.stage = p.teldrive_stage();
            plan.bak = p.teldrive_bak();
            plan.ver = rel.ver.clone();
            plan.sha = String::new();
            // 先问一句本机 exe 自己的版本：kv 里的号只代表「上次记下的」，换了 exe
            // 或上次升级中断后就不可信。多这一轮换来两件事：真的是最新时不再重装，
            // 盘上比上游还新时不拿旧包去覆盖。
            need(
                id,
                state_at("ver", &kv, &plan),
                vec![probe_version_need(&p)],
            )
        }
        "ver" => {
            let cur = detected_version(&rq.provided, "ver", &kv);
            // 盘上真实版本就是「升级前的版本」：回滚时按它回填，别拿新版本号当当前版本。
            plan.old_ver = cur.clone();
            let probed = version_probed(&rq.provided, "ver");
            let now = now_unix(&rq.now);
            let checked = now_local(&rq.now);
            if !ver_gt(&plan.ver, &cur) {
                // 盘上已经是这个版本（或更新）：把真实版本和检查结果一起写回去，
                // 否则刷新面板时版本又显示成 kv 里的旧值。
                let op = checked_op(
                    &kv,
                    if probed { Some(cur.as_str()) } else { None },
                    json!({
                        "latest": plan.ver,
                        "trusted": false,
                        "sha256": "",
                        "checked_at": checked,
                        "checked_unix": now,
                        "release_url": "",
                    }),
                );
                let text = f(&t("upd.up_to_date"), &[&cur]);
                let body = json!({
                    "status": &text,
                    "lamp": "ok",
                    "values": {
                        "cur_version": &cur,
                        "deployed_version": &cur,
                        "latest_version": &plan.ver,
                    },
                    "toast": { "level": "info", "message": &text },
                    "enabled": { "check_update": true, "update": false },
                });
                return done_ops(id, vec![op], body);
            }
            // 校验文件同轮走 http.text 在内存里读：不落盘、也不多占一轮（宿主对
            // `request` 只给 16 轮，按 pid 停服 + 完整回滚正好用完）。
            need(
                id,
                state_at("dl", &kv, &plan),
                vec![
                    need_item("fs.mkdir", "mk", json!({ "path": p.tmp })),
                    need_item("fs.remove", "clean", json!({ "path": plan.unpack })),
                    need_item(
                        "http.download",
                        "zip",
                        json!({ "url": plan.zip_url, "dest": plan.zip_path, "max_bytes": MAX_ZIP }),
                    ),
                    need_item(
                        "http.text",
                        "sums",
                        json!({ "url": plan.sums_url, "timeout_ms": 15000 }),
                    ),
                ],
            )
        }
        "dl" => {
            if let Some(e) = got_err(&rq.provided, "zip") {
                return fail(id, &f(&t("upd.dl_fail"), &[&e]));
            }
            let got_zip = got(&rq.provided, "zip");
            let real = s(got_zip.get("sha256")).to_ascii_lowercase();
            if !is_sha256(&real) {
                // 宿主没给出哈希就没法证明文件是好的，不猜。
                return fail(id, &f(&t("upd.hash_empty"), &[&plan.zip]));
            }
            plan.sha = real;
            // 校验文件是在同一轮里用 http.text 取回来的，这里直接核对，少一轮落盘。
            let sums = got(&rq.provided, "sums");
            if let Some(e) = got_err(&rq.provided, "sums") {
                return fail(id, &f(&t("upd.no_checksum"), &[&plan.ver, &e]));
            }
            let code = sums.get("status").and_then(|v| v.as_u64()).unwrap_or(0);
            if code != 200 {
                let why = f(&t("upd.checksum_http"), &[&code.to_string()]);
                return fail(id, &f(&t("upd.no_checksum"), &[&plan.ver, &why]));
            }
            match checksum_of(&s(sums.get("body")), &plan.zip) {
                None => return fail(id, &f(&t("upd.no_checksum_line"), &[&plan.zip])),
                Some(sum) if sum != plan.sha => {
                    // 下载到的东西和校验文件里写的不是同一个文件：停在这里，exe 一动没动。
                    return fail(
                        id,
                        &f(&t("upd.sum_mismatch"), &[&plan.zip, &sum, &plan.sha]),
                    );
                }
                Some(_) => {}
            }
            let unpack_item = if plan.zip.to_ascii_lowercase().ends_with(".tar.gz")
                || plan.zip.to_ascii_lowercase().ends_with(".tgz")
            {
                need_item(
                    "proc.run",
                    "unz",
                    json!({
                        "program": "sh",
                        "args": [
                            "-c",
                            "mkdir -p \"$1\" && tar -xzf \"$2\" -C \"$1\"",
                            "_",
                            plan.unpack,
                            plan.zip_path,
                        ],
                        "timeout_ms": 180000,
                    }),
                )
            } else {
                need_item(
                    "fs.unzip",
                    "unz",
                    json!({ "zip": plan.zip_path, "dest": plan.unpack, "max_bytes": MAX_ZIP }),
                )
            };
            need(id, state_at("unzip", &kv, &plan), vec![unpack_item])
        }
        "unzip" => {
            if let Some(e) = got_err(&rq.provided, "unz") {
                return fail(id, &f(&t("upd.unzip_fail"), &[&e]));
            }
            let unz = got(&rq.provided, "unz");
            if unz
                .get("code")
                .and_then(|v| v.as_i64())
                .is_some_and(|c| c != 0)
            {
                return fail(id, &f(&t("upd.unzip_fail"), &[&s(unz.get("stderr"))]));
            }
            need(
                id,
                state_at("found", &kv, &plan),
                vec![need_item(
                    "fs.find",
                    "find",
                    json!({ "dir": plan.unpack, "name": p.teldrive_bin_name(), "max_depth": 5 }),
                )],
            )
        }
        "found" => {
            let find = got(&rq.provided, "find");
            let found = s(find.get("path"));
            if found.is_empty() {
                return fail(id, &t("upd.no_exe"));
            }
            plan.found = found.clone();
            let mut list = vec![
                need_item("fs.sha256", "sha", json!({ "path": found })),
                need_item("fs.pe_info", "pe", json!({ "path": found })),
                need_item("fs.copy", "cp", json!({ "from": found, "to": plan.stage })),
            ];
            if p.unix {
                list.push(chmod_exec_need("chmod_stage", &plan.stage));
            }
            need(id, state_at("src", &kv, &plan), list)
        }
        "src" => {
            if let Some(e) = got_err(&rq.provided, "cp") {
                return fail(id, &f(&t("upd.stage_fail"), &[&e]));
            }
            plan.source_sha = s(got(&rq.provided, "sha").get("sha256")).to_ascii_lowercase();
            if !is_sha256(&plan.source_sha) {
                return fail(id, &f(&t("upd.hash_empty"), &[&plan.found]));
            }
            let pe = got(&rq.provided, "pe");
            if pe.get("ok").and_then(|v| v.as_bool()) != Some(true) {
                return fail(id, &f(&t("upd.no_machine"), &[&s(pe.get("error"))]));
            }
            plan.machine = s(pe.get("machine")).to_ascii_lowercase();
            if plan.machine.is_empty() {
                return fail(id, &f(&t("upd.no_machine"), &[&plan.found]));
            }
            if plan.machine != plan.arch {
                return fail(
                    id,
                    &f(&t("upd.arch_mismatch"), &[&plan.machine, &plan.arch]),
                );
            }
            let handle = s(kv_state(&kv).get("proc").and_then(|v| v.get("handle")));
            plan.handle = handle.clone();
            let mut list = vec![
                need_item("fs.sha256", "stsha", json!({ "path": plan.stage })),
                need_item(
                    "fs.copy",
                    "bak",
                    json!({ "from": p.teldrive_exe(), "to": plan.bak }),
                ),
                need_item("fs.sha256", "baksha", json!({ "path": plan.bak })),
                need_item("proc.status", "own", json!({ "handle": handle })),
                need_item(
                    "net.port_open",
                    "port",
                    json!({ "port": port_of(&kv), "timeout_ms": 800 }),
                ),
            ];
            // 便携库的端口跟服务端口同一轮并行探：升级前库要是停着（用户点过
            // 「停止」，它会连 postgres 一起停掉），起新版做健康检查之前必须先把库
            // 临时拉起来，否则新版一连库就退出，用户看到的就是「点了升级没反应」。
            // 多探一个端口不占轮次。
            if crate::svc::uses_portable_db(&kv) {
                list.push(need_item(
                    "net.port_open",
                    "pgport",
                    json!({ "port": crate::svc::pg_port_of(&kv), "timeout_ms": 800 }),
                ));
            }
            need(id, state_at("stage", &kv, &plan), list)
        }
        "stage" => {
            plan.stage_sha = s(got(&rq.provided, "stsha").get("sha256")).to_ascii_lowercase();
            if !is_sha256(&plan.stage_sha) {
                return fail(id, &f(&t("upd.hash_empty"), &[&plan.stage]));
            }
            if plan.stage_sha != plan.source_sha {
                return fail(
                    id,
                    &f(&t("upd.stage_bad"), &[&plan.source_sha, &plan.stage_sha]),
                );
            }
            if let Some(e) = got_err(&rq.provided, "bak") {
                return fail(id, &f(&t("upd.bak_fail"), &[&e]));
            }
            // 备份文件的哈希：回滚把旧 exe 换回来之后要拿它核对，所以现在就记下来。
            plan.backup_sha = s(got(&rq.provided, "baksha").get("sha256")).to_ascii_lowercase();
            if !is_sha256(&plan.backup_sha) {
                return fail(id, &f(&t("upd.bak_hash_bad"), &[&plan.bak]));
            }
            let own = got(&rq.provided, "own");
            let running = own.get("running").and_then(|v| v.as_bool()) == Some(true);
            let open = got(&rq.provided, "port")
                .get("open")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            plan.owned = !plan.handle.is_empty() && running;
            plan.was_running = running || open;
            // 便携库还开着就不用临时起它；外部的库（`mode != "portable"`）不归
            // 本插件管，这里一律当「已就绪」，免得升级去碰别人的 PostgreSQL。
            plan.pg_open = !crate::svc::uses_portable_db(&kv)
                || got(&rq.provided, "pgport")
                    .get("open")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
            if open && !plan.owned {
                // 端口有人监听，但这次没有句柄。可能是本插件上一个 RCGUI 会话起的
                // 进程：句柄随宿主重启丢了，kv 里的 pid 还在。pid 也没有就说明不是
                // 我们起的，绝不按 pid 猜着杀（pid 会被系统复用）。
                let kv_pid = pid_in_kv(&kv);
                if kv_pid == 0 {
                    return fail(id, &f(&t("upd.external"), &[&port_of(&kv).to_string()]));
                }
                return need(
                    id,
                    state_at("stopped_pid", &kv, &plan),
                    vec![crate::svc::kill_need(
                        "stop_pid",
                        kv_pid,
                        &p.teldrive_exe(),
                        &p.log_file,
                    )],
                );
            }
            if plan.owned {
                need(
                    id,
                    state_at("stopped", &kv, &plan),
                    vec![need_item(
                        "proc.stop",
                        "stop",
                        json!({ "handle": plan.handle }),
                    )],
                )
            } else {
                replace_need(id, &kv, &plan)
            }
        }
        // 句柄没了、按 pid 核对停止：PowerShell 只在那个 pid 的映像路径确实是本插件
        // 的 teldrive.exe 时才 taskkill 并回 KILLED，否则回 SKIP 什么都不做。
        "stopped_pid" => {
            let port = port_of(&kv).to_string();
            let run = got(&rq.provided, "stop_pid");
            let killed = got_err(&rq.provided, "stop_pid").is_none()
                && s(run.get("stdout")).contains("KILLED");
            if !killed {
                return fail(id, &f(&t("upd.stop_pid_fail"), &[&port]));
            }
            need(
                id,
                state_at("stopped_pid_verify", &kv, &plan),
                vec![need_item(
                    "net.port_open",
                    "port2",
                    json!({ "port": port_of(&kv), "timeout_ms": 1500 }),
                )],
            )
        }
        "stopped_pid_verify" => {
            if got(&rq.provided, "port2")
                .get("open")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
            {
                // taskkill 说杀了，端口却还通：多半杀错了，或者它自己又起来了。
                // 这时候覆盖 exe 会写出半个文件，停在这里。
                return fail(
                    id,
                    &f(&t("upd.stop_pid_fail"), &[&port_of(&kv).to_string()]),
                );
            }
            replace_need(id, &kv, &plan)
        }
        "stopped" => {
            if let Some(e) = got_err(&rq.provided, "stop") {
                return fail(id, &f(&t("upd.stop_fail"), &[&e]));
            }
            let stopped = got(&rq.provided, "stop")
                .get("stopped")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if !stopped {
                return fail(id, &f(&t("upd.stop_fail"), &[&t("upd.stop_unknown")]));
            }
            replace_need(id, &kv, &plan)
        }
        "swapped" => {
            if let Some(e) = got_err(&rq.provided, "swap") {
                plan.stage_sha = e;
                return rollback(id, &kv, &plan, "upd.swap_fail", false);
            }
            let exe_sha = s(got(&rq.provided, "exesha").get("sha256")).to_ascii_lowercase();
            if exe_sha != plan.source_sha {
                return rollback(id, &kv, &plan, "upd.stage_bad", false);
            }
            plan.stage_sha = exe_sha;
            // 升级前是停的，也先起一次做健康检查，检查完再停回去（见 cleanstop）。
            //
            // 便携库也没起的时候（「停止」会把 teldrive 和 postgres 一起停掉），
            // 必须先把它临时拉起来并等端口真的通，否则新版 teldrive 一连库就退出，
            // 健康检查必然失败、只能回滚 —— 用户看到的就是「点升级没反应」。
            //
            // 升级前服务本来就在跑、却探到库端口不通时（库被别处停了），不额外占
            // 一轮：起库、等端口、起服务在同一轮里顺序发出去，让健康检查去判定。
            if crate::svc::uses_portable_db(&kv) && !plan.pg_open {
                let pg_port = crate::svc::pg_port_of(&kv);
                if !plan.was_running {
                    return need(
                        id,
                        state_at("pg_started", &kv, &plan),
                        vec![
                            crate::svc::pg_start_need("pgstart", &p, pg_port, false),
                            crate::svc::pg_port_wait_need(&p, pg_port),
                        ],
                    );
                }
                return need(
                    id,
                    state_at("started", &kv, &plan),
                    vec![
                        crate::svc::pg_start_need("pgstart", &p, pg_port, keep),
                        crate::svc::pg_port_wait_need(&p, pg_port),
                        start_need(&p, keep),
                    ],
                );
            }
            need(
                id,
                state_at("started", &kv, &plan),
                vec![start_need(&p, keep)],
            )
        }
        // 临时拉起的便携库：起不来或端口等不到就回滚，绝不把新版 teldrive 起在
        // 一个连不上库的环境里陪跑（那样只能白回滚一次，还给用户留一堆日志）。
        "pg_started" => {
            if let Some(e) = got_err(&rq.provided, "pgstart") {
                plan.stage_sha = e;
                return rollback(id, &kv, &plan, "upd.pg_start_fail", false);
            }
            let pg_handle = s(got(&rq.provided, "pgstart").get("handle"));
            if pg_handle.is_empty() {
                plan.stage_sha = t("upd.pg_nohandle");
                return rollback(id, &kv, &plan, "upd.pg_start_fail", false);
            }
            // 句柄与 pid 先记下：下面不管是继续还是回滚，这个库都是本插件起的，
            // 必须收掉（pid 是宿主重启后唯一还能停掉它的依据）。
            plan.temp_pg_handle = pg_handle;
            plan.temp_pg_pid = got(&rq.provided, "pgstart")
                .get("pid")
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            let wait = got(&rq.provided, "pgwait");
            let wait_err = got_err(&rq.provided, "pgwait");
            let ready = wait_err.is_none() && s(wait.get("stdout")).contains("PG_READY");
            if !ready {
                // 宿主超时/能力失败时 `provided.pgwait` 是 `{"_error": "..."}`，
                // stdout 是空的。原因必须优先取它，否则回滚文案里 `{0}` 是空串，
                // 用户只看到「没能临时拉起便携 PostgreSQL：」后面什么都没有。
                let out = s(wait.get("stdout"));
                let err = s(wait.get("stderr"));
                let why = match wait_err {
                    Some(e) => e,
                    None if !out.trim().is_empty() => out,
                    None if !err.trim().is_empty() => err,
                    None => t("upd.pg_wait_timeout"),
                };
                plan.stage_sha = why;
                return rollback(id, &kv, &plan, "upd.pg_start_fail", false);
            }
            need(
                id,
                state_at("started", &kv, &plan),
                vec![start_need(&p, keep)],
            )
        }
        "started" => {
            // 「运行态却发现库没开」那条路把起库、等端口、起服务放在同一轮发出去，
            // 库句柄这里才拿得到。**必须在判断 teldrive 起没起来之前**先记下来：
            // teldrive 起失败要回滚，那个库同样得收掉，否则就是孤儿 postgres。
            if plan.temp_pg_handle.is_empty() {
                plan.temp_pg_handle = s(got(&rq.provided, "pgstart").get("handle"));
                plan.temp_pg_pid = got(&rq.provided, "pgstart")
                    .get("pid")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0);
            }
            if let Some(e) = got_err(&rq.provided, "started") {
                plan.stage_sha = e;
                return rollback(id, &kv, &plan, "upd.start_fail", false);
            }
            plan.new_handle = s(got(&rq.provided, "started").get("handle"));
            plan.new_pid = got(&rq.provided, "started")
                .get("pid")
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            if plan.new_handle.is_empty() {
                // exe 已经换掉了，但拿不到句柄：既停不掉新进程，也不能断定端口上是它。
                // 这时按「回滚」处理会再起一份旧进程跟它抢端口，所以只如实报告。
                return started_unknown(id, &kv, &plan);
            }
            need(
                id,
                state_at("health", &kv, &plan),
                vec![
                    need_item("proc.status", "alive", json!({ "handle": plan.new_handle })),
                    health_probe_need(&p, port_of(&kv)),
                ],
            )
        }
        "health" => {
            // 先确认刚起来的子进程还活着：它要是立刻崩了，端口上应答的可能是别人。
            let alive = got(&rq.provided, "alive")
                .get("running")
                .and_then(|v| v.as_bool());
            if alive != Some(true) {
                plan.stage_sha = t("upd.start_died");
                return rollback(id, &kv, &plan, "upd.start_fail", false);
            }
            let run = got(&rq.provided, "health");
            let code = run.get("code").and_then(|v| v.as_i64()).unwrap_or(-1);
            let out = s(run.get("stdout"));
            let err = s(run.get("stderr"));
            let ready = code == 0 && out.contains("READY");
            if !ready {
                let why = if out.trim().is_empty() { err } else { out };
                plan.stage_sha = why.clone();
                return rollback(id, &kv, &plan, "upd.health_fail", true);
            }
            if plan.was_running {
                cleanup_need(id, &kv, &plan)
            } else {
                // 先停 teldrive、再停为健康检查临时拉起的便携库：顺序反了的话
                // teldrive 会先看到库已关闭，日志里留一串连库失败。
                let mut list = vec![need_item(
                    "proc.stop",
                    "stopnew",
                    json!({ "handle": plan.new_handle }),
                )];
                if !plan.temp_pg_handle.is_empty() {
                    list.push(need_item(
                        "proc.stop",
                        "stoppg",
                        json!({ "handle": plan.temp_pg_handle }),
                    ));
                }
                need(id, state_at("cleanstop", &kv, &plan), list)
            }
        }
        "cleanstop" => {
            // 升级前服务是停的，健康检查后又停回去。proc.stop 会正常返回
            // {stopped:false}（比如进程自己退了又复生），所以不能只看有没有报错。
            let ok = got_err(&rq.provided, "stopnew").is_none()
                && got(&rq.provided, "stopnew")
                    .get("stopped")
                    .and_then(|v| v.as_bool())
                    == Some(true);
            // 临时库的停止结果也要看：句柄有效却回 {stopped:false} 说明它可能还在跑，
            // 收尾时把句柄留在 pgproc 里，用户点「停止」还能把它收掉。
            let pg_ok = plan.temp_pg_handle.is_empty()
                || (got_err(&rq.provided, "stoppg").is_none()
                    && got(&rq.provided, "stoppg")
                        .get("stopped")
                        .and_then(|v| v.as_bool())
                        == Some(true));
            let mut plan2 = plan.clone();
            plan2.temp_pg_left = !pg_ok;
            let warn = if !ok {
                Some(t("upd.stop_restore"))
            } else if !pg_ok {
                Some(f(&t("upd.pg_stop_restore"), &[&plan.temp_pg_handle]))
            } else {
                None
            };
            cleanup_need_with(id, &kv, &plan2, warn, !ok)
        }
        "clean" => {
            // 正常路径上 stage_sha 放的是 exe 的哈希；放别的说明前面的步骤留了警告
            // （升级前是停的，但新进程没停回去）。警告必须露出来，不能当成成功。
            let warn = if plan.stage_sha.is_empty() || is_sha256(&plan.stage_sha) {
                String::new()
            } else {
                plan.stage_sha.clone()
            };
            let (text, lamp) = if warn.is_empty() {
                let text = if plan.was_running {
                    f(&t("upd.done"), &[&plan.ver])
                } else {
                    f(&t("upd.done_stopped"), &[&plan.ver])
                };
                (text, "ok")
            } else {
                (f(&t("upd.done_warn"), &[&plan.ver, &warn]), "warn")
            };
            let level = if lamp == "ok" { "info" } else { "warn" };
            let mut body = json!({
                "status": &text,
                "lamp": lamp,
                "values": {
                    "cur_version": &plan.ver,
                    "deployed_version": &plan.ver,
                    "latest_version": &plan.ver,
                },
                "toast": { "level": level, "message": &text },
            });
            // 0.4.2 这里漏了参数：`upd.hint.trusted` 要一个版本号，不传就在面板上
            // 原样显示 `{0}`。
            if plan.zip_path.is_empty() {
                body["hints"] = json!({ "hint_upd": f(&t("upd.hint.trusted"), &[&plan.ver]) });
            }
            let ver = plan.ver.clone();
            // 新进程要是没停掉就不能把句柄丢掉：否则它还活着，插件却认不出来了。
            // pid 也一起写回：宿主重启后句柄全失效，只剩它能停掉这个进程。
            //
            // `owned` 在这里放「停「停止」那一步的 teldrive 是否还活着」（见
            // cleanup_need_with），`temp_pg_left` 单独表示临时库没停掉 —— 两者
            // 不能混：临时库剩着的时候 teldrive 是停的，写进 proc 会让面板谎报。
            let running = plan.was_running || plan.owned;
            let proc = if running {
                proc_state(&plan.new_handle, plan.new_pid)
            } else {
                Value::Null
            };
            // 临时拉起的便携库怎么收尾：
            // - 升级前跑着、却临时起过库（端口探测失败造成的）：库留着，句柄写回
            //   pgproc，之后「停止」还管得着；
            // - 没能停掉：句柄也写回 pgproc，别把一个活着的 postgres 变成孤儿；
            // - 已经停回：清掉 kv 里可能残留的库句柄。
            let pgproc = if plan.temp_pg_handle.is_empty() {
                None
            } else if temp_pg_to_keep(&plan) {
                Some(proc_state(&plan.temp_pg_handle, plan.temp_pg_pid))
            } else {
                Some(Value::Null)
            };
            let kv2 = kv.clone();
            let ops = vec![state_op(&kv2, move |m| {
                m.insert("version".to_string(), json!(ver));
                m.insert("proc".to_string(), proc);
                if let Some(pg) = pgproc {
                    m.insert("pgproc".to_string(), pg);
                }
                m.insert("upd".to_string(), json!({}));
            })];
            done_ops(id, ops, body)
        }

        // ---------------- 回滚：逐轮检查每一步的结果 ----------------
        "rb_stop" => {
            let r = got(&rq.provided, "rb1");
            let stopped = got_err(&rq.provided, "rb1").is_none()
                && r.get("stopped").and_then(|v| v.as_bool()) == Some(true);
            // 临时库的停止结果：没停掉就记到 plan 里，收尾把句柄写回 pgproc。
            if rq.provided.get("rbpg").is_some() {
                plan.temp_pg_left = !pg_stopped(&rq.provided, "rbpg");
            }
            if !stopped {
                // 新进程还在跑：这时候覆盖 exe 会写出半个文件，也没有东西可恢复。
                return rb_failed(id, &kv, &plan, "upd.rolled_broken_stop");
            }
            let mut list = vec![
                need_item(
                    "fs.copy",
                    "rb2",
                    json!({ "from": plan.bak, "to": p.teldrive_exe() }),
                ),
                need_item("fs.sha256", "rb2sha", json!({ "path": p.teldrive_exe() })),
            ];
            if p.unix {
                list.push(chmod_exec_need("chmod_rb", &p.teldrive_exe()));
            }
            need(id, state_at("rb_copy", &kv, &plan), list)
        }
        "rb_copy" => {
            // 回滚是「新进程没起来」那一路直接走到这里的：临时库的停止结果就在
            // 这一轮里，没停掉就记下来，收尾把句柄写回 pgproc。
            if rq.provided.get("rbpg").is_some() {
                plan.temp_pg_left = plan.temp_pg_left || !pg_stopped(&rq.provided, "rbpg");
            }
            let back = s(got(&rq.provided, "rb2sha").get("sha256")).to_ascii_lowercase();
            if got_err(&rq.provided, "rb2").is_some() || !is_sha256(&back) {
                return rb_failed(id, &kv, &plan, "upd.rolled_broken_restore");
            }
            if !is_sha256(&plan.backup_sha) || back != plan.backup_sha {
                // 写回去的东西跟备份不是同一个文件：不能算恢复成功。
                plan.stage_sha = f(&t("upd.rb_hash_detail"), &[&plan.backup_sha, &back]);
                return rb_failed(id, &kv, &plan, "upd.rolled_broken_hash");
            }
            if plan.was_running {
                need(
                    id,
                    state_at("rb_start", &kv, &plan),
                    vec![start_need(&p, keep)],
                )
            } else {
                finalize_rollback(id, &kv, &plan, true)
            }
        }
        "rb_start" => {
            if let Some(e) = got_err(&rq.provided, "started") {
                plan.stage_sha = e;
                return rb_failed(id, &kv, &plan, "upd.rolled_broken_start");
            }
            let h = s(got(&rq.provided, "started").get("handle"));
            if h.is_empty() {
                // 启起来了却拿不到句柄：不能说「已恢复运行」，也记不下能管它的句柄。
                plan.stage_sha = t("upd.rb_nohandle");
                return rb_failed(id, &kv, &plan, "upd.rolled_broken_start");
            }
            plan.new_handle = h;
            plan.new_pid = got(&rq.provided, "started")
                .get("pid")
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            finalize_rollback(id, &kv, &plan, true)
        }
        // 新进程拿不到句柄、又要收掉临时便携库时的收尾。备份 `teldrive.exe.bak`
        // 故意留着：这种状态下 exe 已经换掉、新进程又认不出来，用户可能还想手动
        // 换回旧版，删掉备份就是把最后一条退路也堵上。
        "unknown_stop" => {
            let pg_ok = pg_stopped(&rq.provided, "stoppg");
            let mut plan2 = plan.clone();
            plan2.temp_pg_left = !pg_ok;
            finish_unknown(id, &kv, &plan2)
        }
        _ => fail(id, &t("action.unknown")),
    }
}

/// `started_unknown` 的收尾：如实报告，临时库停了就清掉 kv 里残留的库句柄。
fn finish_unknown(id: u64, kv: &Value, plan: &Plan) -> Value {
    let mut body = started_unknown_body(plan);
    if temp_pg_to_keep(plan) {
        // 库还在跑（没停掉，或升级前服务在跑所以故意留着）：`status` 与 `toast`
        // 都要带上句柄提示，不能只改 status 让 toast 还停在没有句柄的旧文案上。
        let text = f(
            &t("upd.started_unknown_pg"),
            &[&plan.ver, &plan.temp_pg_handle],
        );
        body["status"] = json!(&text);
        body["toast"] = json!({ "level": "err", "message": &text });
        // 库还活着：句柄与 pid 留在 pgproc，用户点「停止」还收得掉它。
        let pg = proc_state(&plan.temp_pg_handle, plan.temp_pg_pid);
        let kv2 = kv.clone();
        let ops = vec![state_op(&kv2, move |m| {
            m.insert("pgproc".to_string(), pg);
        })];
        return done_ops(id, ops, body);
    }
    if plan.temp_pg_handle.is_empty() {
        return done(id, body);
    }
    let kv2 = kv.clone();
    let ops = vec![state_op(&kv2, |m| {
        m.insert("pgproc".to_string(), Value::Null);
    })];
    done_ops(id, ops, body)
}

/// 覆盖 exe 并重新算哈希核对（写文件和算哈希放同一轮）。
fn replace_need(id: u64, kv: &Value, plan: &Plan) -> Value {
    let p = paths_of(kv);
    let mut list = vec![need_item(
        "fs.copy",
        "swap",
        json!({ "from": plan.stage, "to": p.teldrive_exe() }),
    )];
    if p.unix {
        list.push(chmod_exec_need("chmod_swap", &p.teldrive_exe()));
    }
    list.push(need_item(
        "fs.sha256",
        "exesha",
        json!({ "path": p.teldrive_exe() }),
    ));
    need(id, state_at("swapped", kv, plan), list)
}

fn cleanup_need(id: u64, kv: &Value, plan: &Plan) -> Value {
    cleanup_need_with(id, kv, plan, None, false)
}

/// 删掉下载的 zip、解包目录，以及升级成功后 bin 里那两个大文件
/// （`teldrive.new.exe` 与 `teldrive.exe.bak`，一个约 90 MB）。
///
/// 删不掉不算升级失败，下轮升级开始时还会再清一次。
///
/// `keep_proc`：新起的 teldrive 没停回去，句柄必须留在 `proc` 里，否则它还活着、
/// 插件却认不出来（用户点停止会被拒，再升级也会以为端口上是别人的）。
fn cleanup_need_with(
    id: u64,
    kv: &Value,
    plan: &Plan,
    warn: Option<String>,
    keep_proc: bool,
) -> Value {
    let mut plan2 = plan.clone();
    plan2.stage_sha = warn.unwrap_or_default();
    plan2.owned = keep_proc;
    let mut list = vec![
        need_item("fs.remove", "rmzip", json!({ "path": plan.zip_path })),
        need_item("fs.remove", "rmunz", json!({ "path": plan.unpack })),
    ];
    // 升级已经成功，暂存文件与备份就没用了。不删的话每升一次级，bin 目录里
    // 就永久留下约 180 MB。
    if !plan.stage.is_empty() {
        list.push(need_item(
            "fs.remove",
            "rmstage",
            json!({ "path": plan.stage }),
        ));
    }
    if !plan.bak.is_empty() {
        list.push(need_item("fs.remove", "rmbak", json!({ "path": plan.bak })));
    }
    need(id, state_at("clean", kv, &plan2), list)
}

/// 回滚里「停临时库」的结果：句柄有效、宿主回 `stopped:true` 才算停掉了。
fn pg_stopped(provided: &Value, key: &str) -> bool {
    got_err(provided, key).is_none()
        && got(provided, key).get("stopped").and_then(|v| v.as_bool()) == Some(true)
}

/// 回滚时把临时拉起的便携库也停掉，绝不留下孤儿 `postgres.exe`。
///
/// 放进同一轮的 `list` 里（宿主按序执行 need）：先停新进程、再停库。
///
/// **只在 `!plan.was_running` 时停**：升级前服务本来就在跑、只是库端口探测没通
/// （库其实还活着，见 `swapped` 步同轮补起的那条路），回滚还要靠这个库把旧版
/// `teldrive.exe` 拉起来。这时候停库，旧版一起来就会 `5432 connection refused`
/// 退出，回滚直接失败（`upd.rolled_broken_start`）。库留着，句柄在
/// `finalize_rollback` / `rb_failed` 里写回 `pgproc`。
fn push_pg_stop(list: &mut Vec<Value>, plan: &Plan, key: &str) {
    if !plan.was_running && !plan.temp_pg_handle.is_empty() {
        list.push(need_item(
            "proc.stop",
            key,
            json!({ "handle": plan.temp_pg_handle }),
        ));
    }
}

/// 临时库句柄要不要写回 `pgproc`：升级前服务在跑（库得留着），或者库没停掉。
/// 与 `clean` 步的收尾口径完全一致。
fn temp_pg_to_keep(plan: &Plan) -> bool {
    !plan.temp_pg_handle.is_empty() && (plan.was_running || plan.temp_pg_left)
}

fn rollback(id: u64, kv: &Value, plan: &Plan, key: &str, new_running: bool) -> Value {
    let mut plan2 = plan.clone();
    plan2.stage_sha = f(&t(key), &[&plan.stage_sha]);
    plan2.owned = new_running;
    if new_running && !plan.new_handle.is_empty() {
        // 显式 `Vec<Value>`：下面还要把临时库那一条推进来，先建好再 push，
        // 别让 `vec!` 宏的单个元素被 rustfmt 折成一行。
        let mut list: Vec<Value> = Vec::new();
        list.push(need_item(
            "proc.stop",
            "rb1",
            json!({ "handle": plan.new_handle }),
        ));
        push_pg_stop(&mut list, plan, "rbpg");
        need(id, state_at("rb_stop", kv, &plan2), list)
    } else {
        let p = paths_of(kv);
        let mut list = vec![
            need_item(
                "fs.copy",
                "rb2",
                json!({ "from": plan.bak, "to": p.teldrive_exe() }),
            ),
            need_item("fs.sha256", "rb2sha", json!({ "path": p.teldrive_exe() })),
        ];
        if p.unix {
            list.push(chmod_exec_need("chmod_rb", &p.teldrive_exe()));
        }
        // 新进程没起来（或起不来）：临时库仍然要收掉，同一轮里顺序发出去。
        push_pg_stop(&mut list, plan, "rbpg");
        need(id, state_at("rb_copy", kv, &plan2), list)
    }
}

/// 回滚彻底失败时的收尾：照样要弹红色 toast（0.4.3 这里漏了，用户只看到面板
/// 一句话，体感就是「点升级毫无反应」），并把没停掉的临时库句柄留在 pgproc。
fn rb_failed(id: u64, kv: &Value, plan: &Plan, key: &str) -> Value {
    let text = f(&t(key), &[&plan.stage_sha]);
    let mut body = progress_body(&old_of(kv, plan), &plan.ver, text.clone(), "err");
    body["toast"] = json!({ "level": "err", "message": &text });
    body["hints"] = json!({ "hint_upd": t("upd.rolled_broken_hint") });
    // 升级前服务在跑（库留着给旧版重启用）或库没停掉：句柄与 pid 写回 pgproc，
    // 否则那个 postgres 就再也管不着了。口径与 finalize_rollback / clean 一致。
    let pgproc = if temp_pg_to_keep(plan) {
        Some(proc_state(&plan.temp_pg_handle, plan.temp_pg_pid))
    } else {
        None
    };
    let kv2 = kv.clone();
    let ops = vec![state_op(&kv2, move |m| {
        if let Some(pg) = pgproc {
            m.insert("pgproc".to_string(), pg);
        }
    })];
    done_ops(id, ops, body)
}

/// 新 exe 已经落到盘上，但宿主没给出新进程的句柄。
///
/// 这种时候既不能假装失败得上一个「已恢复」的结论（恢复旧 exe 再起一次，会和
/// 那个还活着、却认不出来的新进程同时抢端口），也不能替用户拍板停掉它。所以
/// 不动 exe、不发任何进程动作，把现状和该查什么写进结果。
///
/// 唯一要做的是把「为了做健康检查而临时拉起」的便携库收掉：那个库是本插件起的，
/// 和认不出来的新进程无关，留着就是孤儿。它需要一个 `proc.stop`，所以要多一轮。
fn started_unknown(id: u64, kv: &Value, plan: &Plan) -> Value {
    // 升级前服务本来就在跑（库其实活着，只是端口探测没通）：库留着 —— 那个认不出
    // 来的新进程可能正连着它，停掉只会让它也连不上库。句柄与 pid 写回 pgproc。
    if plan.temp_pg_handle.is_empty() || plan.was_running {
        let mut plan2 = plan.clone();
        plan2.temp_pg_left = plan.was_running;
        return finish_unknown(id, kv, &plan2);
    }
    let mut plan2 = plan.clone();
    plan2.temp_pg_left = true;
    need(
        id,
        state_at("unknown_stop", kv, &plan2),
        vec![need_item(
            "proc.stop",
            "stoppg",
            json!({ "handle": plan.temp_pg_handle }),
        )],
    )
}

fn started_unknown_body(plan: &Plan) -> Value {
    let text = f(&t("upd.started_unknown"), &[&plan.ver]);
    // 这里 exe 确实已经换成新版了，`cur_version` 就照实填新版 —— 与回滚不同，
    // 没有「原来的 exe 已恢复」这回事。
    let mut body = progress_body(&plan.ver, &plan.ver, text.clone(), "err");
    body["toast"] = json!({ "level": "err", "message": &text });
    body["hints"] = json!({ "hint_upd": t("upd.rolled_broken_hint") });
    // 检查结果仍然可信：别把升级按钮置灰，用户处理后可以直接再试。
    body["enabled"] = json!({ "check_update": true, "update": true });
    body
}

/// 写回 `_state.proc`。pid 为 0（旧宿主没给）时只写句柄，别塞一个假 pid 进去。
fn proc_state(handle: &str, pid: u64) -> Value {
    if pid > 0 {
        json!({ "handle": handle, "pid": pid })
    } else {
        json!({ "handle": handle })
    }
}

/// 升级前盘上的真实版本。回滚时 `cur_version` / `deployed_version` 必须回填它，
/// 不能拿 `plan.ver`（新版本号）冒充「当前版本」。
fn old_of(kv: &Value, plan: &Plan) -> String {
    if plan.old_ver.is_empty() {
        cur_version(kv)
    } else {
        plan.old_ver.clone()
    }
}

fn finalize_rollback(id: u64, kv: &Value, plan: &Plan, started: bool) -> Value {
    let old = old_of(kv, plan);
    let status = if plan.was_running && started {
        f(&t("upd.rolled_running"), &[&plan.stage_sha])
    } else {
        f(&t("upd.rolled_stopped"), &[&plan.stage_sha])
    };
    // 版本号填回升级前那个：升级没成，面板上的「当前版本」不能显示成新版本，
    // 否则用户以为升级成功、再看日志才发现回滚了。
    let mut body = progress_body(&old, &plan.ver, status.clone(), "err");
    body["toast"] = json!({ "level": "err", "message": &status });
    body["hints"] = json!({ "hint_upd": t("upd.rolled_hint") });
    // 回滚结束，升级按钮必须立刻能再点：0.4.3 把 `upd` 清成 `{}`，宿主读不到
    // `trusted` 就把按钮置灰，用户体感是「点了升级毫无反应」。
    body["enabled"] = json!({ "check_update": true, "update": true });
    // 旧进程要是已经用原参数起来了，句柄必须留在 kv 里：进程活着而插件认不出来，
    // 之后用户点停止会被拒，再次升级也会以为「端口上的不是自己的」而拒绝。
    // 没重启成功（或本来就没在跑）时不要动 proc，别把仍然有效的旧句柄抹掉。
    let keep = if plan.was_running && started && !plan.new_handle.is_empty() {
        Some(proc_state(&plan.new_handle, plan.new_pid))
    } else {
        None
    };
    // 临时拉起的便携库怎么收尾（与 clean 步同一口径）：
    // - 升级前服务在跑（库其实活着、只是探测没通，回滚要靠它拉起旧版）：留着，
    //   句柄与 pid 写回 pgproc；
    // - 没能停掉：同样写回，别把一个活着的 postgres 变成孤儿；
    // - 已经停回：不动 pgproc。
    let pg = if temp_pg_to_keep(plan) {
        Some(proc_state(&plan.temp_pg_handle, plan.temp_pg_pid))
    } else {
        None
    };
    let kv2 = kv.clone();
    let ops = vec![state_op(&kv2, move |m| {
        if let Some(proc) = keep {
            m.insert("proc".to_string(), proc);
        }
        if let Some(pg) = pg {
            m.insert("pgproc".to_string(), pg);
        }
        // 不清 `upd`：保留上次检查结果（`latest` / `trusted` / `sha256`），
        // 面板才能显示「有新版本、可以重试」。
    })];
    done_ops(id, ops, body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::Rq;
    use serde_json::Map;

    const NEW_VER: &str = "9.9.9";
    const SUM: &str = "1111111111111111111111111111111111111111111111111111111111111111";
    const EXE: &str = "2222222222222222222222222222222222222222222222222222222222222222";

    fn release_json(name: &str, tag: &str) -> String {
        json!({
            "tag_name": tag,
            "assets": [
                { "name": "teldrive_checksums.txt" },
                { "name": name },
            ]
        })
        .to_string()
    }

    /// 一个假的宿主：按 need 里的 cap + params 造结果，并记下调用序列。
    struct Fake {
        kv: Value,
        zip_name: String,
        /// 校验文件内容
        sums: String,
        /// 下载回来的 zip 真实哈希
        zip_sha: String,
        machine: String,
        /// 解包出来的 exe 的哈希
        source_sha: String,
        /// 复制到暂存位之后算出来的哈希（默认等于 source_sha）
        stage_sha: String,
        /// 覆盖之后 exe 的哈希（默认等于 source_sha）
        exe_sha: String,
        /// 备份文件 teldrive.exe.bak 的哈希（默认等于 source_sha）
        bak_sha: String,
        port_open: bool,
        running: bool,
        /// 这个宿主发出去过的进程句柄。真实宿主只认自己发过的句柄，别的都不认。
        handles: Vec<String>,
        start_fails: bool,
        /// 起得来但宿主不给句柄（真实宿主可能这样：进程跑起来了，身份没拿到）
        start_nohandle: bool,
        /// 停的时候返回 {stopped:false}（进程自己退了又复生之类）
        stop_stopped: bool,
        /// 前几次 proc.stop 允许成功；超过就回 {stopped:false}。
        /// 用来区分「原进程停不掉」和「回滚时新进程停不掉」。
        stop_true_times: usize,
        /// 本次 proc.start 铸出来的句柄：它对应的进程是活的，跟升级前在不在跑无关
        started_handle: Option<String>,
        health_ok: bool,
        /// 本机 `teldrive.exe version` 的输出（空串 = 探测失败）
        version_out: String,
        /// PowerShell 核对 pid 之后回什么：`KILLED` / `SKIP`
        kill_out: String,
        /// `fs.meta` 说 exe 在不在
        exe_exists: bool,
        /// 取校验文件（http.text）时是否失败
        sums_fail: bool,
        /// 取校验文件时返回的 HTTP 状态码（默认 200）
        sums_status: u64,
        /// 健康检查 `proc.run` 被调用了几次（版本探测也用 proc.run，要分开数）
        health_calls: usize,
        copy_fails: Vec<String>,
        calls: Vec<String>,
        /// `cap/key` 形式，用来断言某一轮具体发了哪几个动作（`calls` 只有 cap）。
        tags: Vec<String>,
        /// 每次 `proc.start` 的完整参数：用来断言 `keep_on_exit` 跟着「随软件启停」走。
        start_params: Vec<Value>,
        states: Vec<Value>,
        /// 便携数据库端口是否通（升级时靠它决定要不要临时起库）
        pg_open: bool,
        /// 起便携库时回错（库起不来）
        pg_start_fails: bool,
        /// 起便携库但不给句柄
        pg_start_nohandle: bool,
        /// 库端口能不能等到通（false = 等满 15 次仍超时）
        pg_ready: bool,
        /// 等库端口那一次 `proc.run` 被宿主超时杀掉，回来的只有 `_error`
        pg_wait_error: bool,
        /// 停库时回 {stopped:false}（库停不掉）
        pg_stop_stopped: bool,
        /// 起过几次便携库
        pg_starts: usize,
        /// 停过几次便携库
        pg_stops: usize,
    }

    impl Fake {
        fn new() -> Fake {
            Fake {
                kv: json!({ "root": "C:\\data\\plugins\\teldrive", "port": 8080,
                            "proc": { "handle": "teldrive#1" }, "version": "2.0.0" }),
                zip_name: format!("teldrive-{NEW_VER}-windows-amd64.zip"),
                sums: format!(
                    "{SUM}  teldrive-{NEW_VER}-windows-amd64.zip\n3333  teldrive-{NEW_VER}-windows-arm64.zip\n"
                ),
                zip_sha: SUM.to_string(),
                machine: "amd64".to_string(),
                source_sha: EXE.to_string(),
                stage_sha: EXE.to_string(),
                exe_sha: EXE.to_string(),
                bak_sha: EXE.to_string(),
                port_open: false,
                running: true,
                handles: vec!["teldrive#1".to_string()],
                start_fails: false,
                start_nohandle: false,
                stop_stopped: true,
                stop_true_times: usize::MAX,
                started_handle: None,
                health_ok: true,
                version_out: String::new(),
                kill_out: "KILLED".to_string(),
                exe_exists: true,
                sums_fail: false,
                sums_status: 200,
                health_calls: 0,
                copy_fails: vec![],
                calls: vec![],
                tags: vec![],
                start_params: vec![],
                states: vec![],
                pg_open: false,
                pg_start_fails: false,
                pg_start_nohandle: false,
                pg_ready: true,
                pg_wait_error: false,
                pg_stop_stopped: true,
                pg_starts: 0,
                pg_stops: 0,
            }
        }

        fn err(msg: &str) -> Value {
            json!({ "_error": msg })
        }

        fn answer(&mut self, cap: &str, params: &Value) -> Value {
            let path = s(params.get("path"));
            let from = s(params.get("from"));
            let to = s(params.get("to"));
            match cap {
                "env.info" => json!({ "arch": "x86_64", "data_dir": "C:\\data" }),
                "kv.get_all" => json!({ "_state": self.kv }),
                "http.text" => {
                    let url = s(params.get("url"));
                    if url.ends_with(SUMS_ASSET) {
                        if self.sums_fail {
                            Fake::err("模拟超时")
                        } else if self.sums_status != 200 {
                            json!({ "status": self.sums_status, "body": "" })
                        } else {
                            json!({ "status": 200, "body": self.sums })
                        }
                    } else if url.contains("api.github.com") {
                        json!({
                            "status": 200,
                            "body": release_json(&self.zip_name, &format!("v{NEW_VER}")),
                        })
                    } else {
                        json!({ "status": 200, "body": "ok" })
                    }
                }
                "fs.meta" => json!({
                    "exists": self.exe_exists,
                    "is_file": true,
                    "size": if self.exe_exists { 1024 } else { 0 },
                }),
                "fs.mkdir" | "fs.remove" => json!({ "ok": true }),
                "http.download" => {
                    let url = s(params.get("url"));
                    if url.ends_with(SUMS_ASSET) {
                        json!({ "path": path, "bytes": 10, "sha256": "4444" })
                    } else {
                        json!({ "path": path, "bytes": 27, "sha256": self.zip_sha })
                    }
                }
                "fs.read_text" => json!({ "text": self.sums, "size": self.sums.len() }),
                "fs.unzip" => json!({ "files": 3, "dest": path }),
                "fs.find" => {
                    json!({ "path": format!("{}\\teldrive.exe", s(params.get("dir"))), "found": true })
                }
                "fs.sha256" => {
                    let sha = if path.ends_with("teldrive.new.exe") {
                        self.stage_sha.clone()
                    } else if path.ends_with("teldrive.exe.bak") {
                        self.bak_sha.clone()
                    } else if path.ends_with("teldrive.exe") {
                        self.exe_sha.clone()
                    } else {
                        self.source_sha.clone()
                    };
                    json!({ "sha256": sha, "size": 1024 })
                }
                "fs.pe_info" => json!({
                    "ok": true, "desc": "x64", "machine": self.machine,
                    "subsystem": "console", "bits": "64",
                }),
                "fs.copy" => {
                    if self.copy_fails.iter().any(|p| p == &from || p == &to) {
                        Fake::err("目标被占用")
                    } else {
                        json!({ "ok": true, "to": to })
                    }
                }
                "proc.status" => {
                    // 真实宿主按 handle 认进程；handle 不是本插件起的就回报“不认识”。
                    let handle = s(params.get("handle"));
                    if !self.handles.iter().any(|h| h == &handle) {
                        json!({ "running": false, "exit_code": -1, "known": false })
                    } else {
                        // 本次刚起的进程是活的，跟「升级前本来就在跑」无关。
                        let live = self.running || self.started_handle.as_deref() == Some(&handle);
                        json!({ "running": live, "pid": 4242 })
                    }
                }
                "proc.stop" => {
                    let handle = s(params.get("handle"));
                    if !self.handles.iter().any(|h| h == &handle) {
                        Fake::err("不认识这个进程句柄")
                    } else if handle.starts_with("pg#") {
                        // 便携库的句柄：单独数，库的停止结果与 teldrive 互不影响。
                        self.pg_stops += 1;
                        let stopped = self.pg_stop_stopped;
                        if stopped {
                            self.pg_open = false;
                        }
                        json!({ "stopped": stopped })
                    } else {
                        // 第几次调用（calls 里已含本次）：用来让后面的那次停失败
                        let nth = self.calls.iter().filter(|c| *c == "proc.stop").count();
                        json!({ "stopped": self.stop_stopped && nth <= self.stop_true_times })
                    }
                }
                "proc.start" => {
                    self.start_params.push(params.clone());
                    let program = s(params.get("program"));
                    if program.ends_with("postgres.exe") {
                        // 便携库：独立的失败/无句柄开关，句柄以 pg# 开头，
                        // 停的时候才能跟 teldrive 分开数。
                        self.pg_starts += 1;
                        if self.pg_start_fails {
                            return Fake::err("postgres 启动后立刻退出（退出码 1）");
                        }
                        if self.pg_start_nohandle {
                            return json!({ "handle": "", "pid": 5433 });
                        }
                        if self.pg_ready {
                            self.pg_open = true;
                        }
                        let h = format!("pg#{}", self.pg_starts + 8);
                        self.handles.push(h.clone());
                        return json!({ "handle": h, "pid": 5433 });
                    }
                    if self.start_fails {
                        Fake::err("进程启动后立刻退出（退出码 1）")
                    } else if self.start_nohandle {
                        json!({ "handle": "", "pid": 4343 })
                    } else {
                        // 起一次发一个句柄，宿主从此认得它。
                        let n = self.handles.len();
                        let h = format!("teldrive#{}", n + 8);
                        self.handles.push(h.clone());
                        self.started_handle = Some(h.clone());
                        json!({ "handle": h, "pid": 4343 })
                    }
                }
                "proc.run" => {
                    let args = params
                        .get("args")
                        .and_then(|v| v.as_array())
                        .cloned()
                        .unwrap_or_default();
                    let script = format!("{args:?}");
                    if args.iter().any(|a| a.as_str() == Some("version")) {
                        json!({ "code": 0, "stdout": self.version_out, "stderr": "" })
                    } else if script.contains("taskkill") {
                        // 真实脚本只在映像路径确实是本插件的 exe 时才回 KILLED；
                        // 回 KILLED 之后端口就不再通。
                        if self.kill_out.contains("KILLED") {
                            self.port_open = false;
                        }
                        json!({ "code": 0, "stdout": self.kill_out, "stderr": "" })
                    } else if script.contains("PG_READY") {
                        // 等便携库端口的那个有界轮询脚本。
                        if self.pg_wait_error {
                            // 宿主超时把 proc.run 杀掉：provided 里只有 `_error`，
                            // 没有 stdout，跟真实宿主返回的形状一致。
                            Fake::err("proc.run 超时（30000ms）被宿主终止")
                        } else if self.pg_ready {
                            self.pg_open = true;
                            json!({ "code": 0, "stdout": "PG_READY", "stderr": "" })
                        } else {
                            json!({ "code": 1, "stdout": "PG_TIMEOUT", "stderr": "" })
                        }
                    } else {
                        self.health_calls += 1;
                        json!({
                            "code": if self.health_ok { 0 } else { 1 },
                            "stdout": if self.health_ok { "READY 200 ok" } else { "TIMEOUT" },
                            "stderr": "",
                        })
                    }
                }
                "net.port_open" => {
                    let port = params.get("port").and_then(|v| v.as_u64()).unwrap_or(0);
                    if port == 5432 {
                        json!({ "open": self.pg_open })
                    } else {
                        json!({ "open": self.port_open })
                    }
                }
                other => panic!("unexpected capability in test: {other}"),
            }
        }
    }

    /// 走真实的 dispatch，把 need 一个个喂回去，最后返回收尾那一轮的回包。
    fn drive(f: &mut Fake, action: &str) -> Value {
        drive_with(f, action, json!({}))
    }

    fn drive_with(f: &mut Fake, action: &str, form: Value) -> Value {
        let (out, _) = drive_rounds(f, action, form);
        out
    }

    /// 同 [`drive_with`]，另外把用掉的轮数带回来：宿主对 `method: "request"`
    /// 只给 16 轮，升级各条路径必须严格落在预算内。
    fn drive_rounds(f: &mut Fake, action: &str, form: Value) -> (Value, usize) {
        let mut provided = Map::new();
        let mut state = Value::Null;
        let mut rounds = 0;
        for _ in 0..24 {
            rounds += 1;
            let params = json!({
                "action": action,
                "form": form,
                "provided": Value::Object(provided),
                "state": state,
                "lang": "zh",
            });
            let out = crate::dispatch(1, &params);
            if let Some(list) = out.get("need").and_then(|v| v.as_array()) {
                f.states
                    .push(out.get("state").cloned().unwrap_or(Value::Null));
                provided = Map::new();
                for item in list.clone() {
                    let cap = s(item.get("cap"));
                    let key = s(item.get("key"));
                    let p = item.get("params").cloned().unwrap_or(Value::Null);
                    f.calls.push(cap.clone());
                    f.tags.push(format!("{cap}/{key}"));
                    let v = f.answer(&cap, &p);
                    provided.insert(key, v);
                }
                state = out.get("state").cloned().unwrap_or(Value::Null);
                continue;
            }
            return (out, rounds);
        }
        panic!("状态机 24 轮内没有结束");
    }

    fn body_of(out: &Value) -> Value {
        out.get("result")
            .and_then(|r| r.get("body"))
            .cloned()
            .unwrap_or(Value::Null)
    }

    fn status_of(out: &Value) -> String {
        s(body_of(out).get("status"))
    }

    /// 收尾那一轮写进 `_state` 的东西（`kv.set` 的 value）。
    fn kv_set_value(out: &Value) -> Value {
        out.get("ops")
            .and_then(|v| v.as_array())
            .and_then(|a| {
                a.iter()
                    .find(|op| op.get("key").and_then(|k| k.as_str()) == Some("_state"))
            })
            .and_then(|op| op.get("value"))
            .cloned()
            .unwrap_or(Value::Null)
    }

    #[test]
    fn happy_path_replaces_the_exe_and_keeps_the_version() {
        let mut f = Fake::new();
        f.port_open = true;
        f.running = true;
        let out = drive(&mut f, "update");
        let status = status_of(&out);
        assert!(status.contains(NEW_VER), "status was {status}");
        assert_eq!(
            body_of(&out).get("lamp").and_then(|v| v.as_str()),
            Some("ok")
        );
        assert!(
            f.calls.iter().any(|c| c == "proc.stop"),
            "should stop the owned process"
        );
        assert!(
            f.calls.iter().any(|c| c == "proc.start"),
            "should restart it"
        );
        assert!(
            !f.calls.iter().any(|c| c == "taskkill"),
            "never kill by pid"
        );
        // ops 里必须写新版本
        let ops = out
            .get("ops")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        assert!(
            format!("{ops:?}").contains(NEW_VER),
            "ops should record the new version"
        );
    }

    #[test]
    fn a_bad_zip_checksum_never_touches_the_exe() {
        let mut f = Fake::new();
        f.port_open = true;
        f.zip_sha = "9999999999999999999999999999999999999999999999999999999999999999".to_string();
        let out = drive(&mut f, "update");
        assert_eq!(
            body_of(&out).get("lamp").and_then(|v| v.as_str()),
            Some("err")
        );
        assert!(f.calls.iter().any(|c| c == "http.download"));
        assert!(
            !f.calls.iter().any(|c| c == "fs.copy"),
            "must not copy anything: {:?}",
            f.calls
        );
        assert!(
            !f.calls.iter().any(|c| c == "proc.stop"),
            "must not stop the service"
        );
        assert!(!f.calls.iter().any(|c| c == "proc.start"));
    }

    #[test]
    fn a_stage_hash_that_differs_from_the_source_aborts_before_stopping() {
        let mut f = Fake::new();
        f.port_open = true;
        f.stage_sha =
            "8888888888888888888888888888888888888888888888888888888888888888".to_string();
        let out = drive(&mut f, "update");
        assert_eq!(
            body_of(&out).get("lamp").and_then(|v| v.as_str()),
            Some("err")
        );
        assert!(
            !f.calls.iter().any(|c| c == "proc.stop"),
            "no stop before the hash matches"
        );
        assert!(
            !f.calls.iter().any(|c| c == "proc.start"),
            "no start before the hash matches"
        );
        assert_eq!(f.health_calls, 0, "no health probe");
    }

    #[test]
    fn an_empty_machine_is_a_failure_not_a_skip() {
        let mut f = Fake::new();
        f.machine = String::new();
        let out = drive(&mut f, "update");
        assert_eq!(
            body_of(&out).get("lamp").and_then(|v| v.as_str()),
            Some("err")
        );
        assert!(status_of(&out).contains("PE") || status_of(&out).contains("架构"));
    }

    #[test]
    fn an_open_port_without_our_handle_refuses_to_update() {
        let mut f = Fake::new();
        f.port_open = true;
        f.kv = json!({ "root": "C:\\data\\plugins\\teldrive", "port": 8080, "version": "2.0.0" });
        let out = drive(&mut f, "update");
        assert_eq!(
            body_of(&out).get("lamp").and_then(|v| v.as_str()),
            Some("err")
        );
        assert!(
            !f.calls.iter().any(|c| c == "proc.stop"),
            "never kill an unknown process"
        );
        assert!(!f.calls.iter().any(|c| c == "proc.start"));
    }

    #[test]
    fn a_failed_health_check_restores_the_backup_and_reports_it() {
        let mut f = Fake::new();
        f.port_open = true;
        f.health_ok = false;
        let out = drive(&mut f, "update");
        let body = body_of(&out);
        let lamp = body.get("lamp").and_then(|v| v.as_str());
        assert_eq!(lamp, Some("err"), "status was {}", status_of(&out));
        let copies = f.calls.iter().filter(|c| *c == "fs.copy").count();
        assert!(
            copies >= 2,
            "expected stage copy + backup restore, saw {}",
            copies
        );
        assert!(status_of(&out).contains("回滚") || status_of(&out).contains("恢复"));
    }

    #[test]
    fn a_failed_swap_copy_rolls_back() {
        let mut f = Fake::new();
        f.port_open = true;
        f.copy_fails = vec!["C:\\data\\plugins\\teldrive\\bin\\teldrive.exe".to_string()];
        let out = drive(&mut f, "update");
        assert_eq!(
            body_of(&out).get("lamp").and_then(|v| v.as_str()),
            Some("err")
        );
    }

    #[test]
    fn the_plan_survives_every_step() {
        let mut f = Fake::new();
        f.port_open = true;
        let out = drive(&mut f, "update");
        assert_eq!(
            body_of(&out).get("lamp").and_then(|v| v.as_str()),
            Some("ok")
        );
        // 字段是一步步填出来的（先有 zip 路径，再有哈希，再有暂存路径），
        // 所以断言的是「填上之后不许再丢」，而不是每一步都齐全。
        let (mut seen_zip, mut sha_seen, mut stage_seen) = (0, false, false);
        for st in &f.states {
            let step = s(st.get("step"));
            let p = Plan::of(st.get("plan").unwrap_or(&Value::Null));
            if p.zip_path.is_empty() {
                assert!(
                    !sha_seen && !stage_seen,
                    "plan shrank back to nothing at step {step}"
                );
                continue;
            }
            seen_zip += 1;
            assert_eq!(p.ver, NEW_VER, "version lost at step {step}");
            assert!(!p.zip_path.is_empty(), "zip path lost at step {step}");
            if p.sha.is_empty() {
                assert!(!sha_seen, "zip checksum lost at step {step}");
            } else {
                assert_eq!(p.sha, SUM, "wrong zip checksum at step {step}");
                sha_seen = true;
            }
            if p.stage.is_empty() {
                assert!(!stage_seen, "stage path lost at step {step}");
            } else {
                stage_seen = true;
            }
        }
        assert!(
            seen_zip >= 6,
            "plan should be visible across steps, saw {seen_zip}"
        );
        assert!(
            sha_seen && stage_seen,
            "checksum or stage path never reached later steps"
        );
    }

    #[test]
    fn a_stopped_service_is_left_stopped() {
        let mut f = Fake::new();
        f.port_open = false;
        f.running = false;
        f.kv = json!({ "root": "C:\\data\\plugins\\teldrive", "port": 8080, "version": "2.0.0" });
        let out = drive(&mut f, "update");
        assert_eq!(
            body_of(&out).get("lamp").and_then(|v| v.as_str()),
            Some("ok")
        );
        // 起一次做健康检查，然后停回去
        assert!(f.calls.iter().any(|c| c == "proc.start"));
        let last_stop = f.calls.iter().position(|c| c == "proc.stop");
        assert!(last_stop.is_some(), "must stop again: {:?}", f.calls);
        let ops = format!("{:?}", out.get("ops"));
        assert!(
            ops.contains("null") || ops.contains("Null"),
            "proc should be cleared: {ops}"
        );
    }

    #[test]
    fn check_reports_up_to_date_when_the_release_is_not_newer() {
        let mut f = Fake::new();
        f.kv = json!({ "root": "C:\\data\\plugins\\teldrive", "port": 8080, "version": "9.9.9" });
        let out = drive(&mut f, "check_update");
        assert_eq!(
            body_of(&out).get("lamp").and_then(|v| v.as_str()),
            Some("ok")
        );
        assert!(status_of(&out).contains("9.9.9"));
    }

    #[test]
    fn check_refuses_when_the_checksum_file_has_no_line_for_the_zip() {
        let mut f = Fake::new();
        f.sums = "aa  teldrive-0.0.1-windows-amd64.zip\n".to_string();
        let out = drive(&mut f, "check_update");
        assert_eq!(
            body_of(&out).get("lamp").and_then(|v| v.as_str()),
            Some("warn")
        );
        let enabled = body_of(&out).get("enabled").cloned().unwrap_or(Value::Null);
        assert_eq!(enabled.get("update").and_then(|v| v.as_bool()), Some(false));
    }

    #[test]
    fn checksum_lines_are_parsed_with_and_without_a_star() {
        let a = format!("{SUM}  dist/teldrive.zip\n");
        let b = format!("{SUM} *teldrive.zip\n");
        assert_eq!(checksum_of(&a, "teldrive.zip").as_deref(), Some(SUM));
        assert_eq!(checksum_of(&b, "teldrive.zip").as_deref(), Some(SUM));
        assert_eq!(checksum_of(&a, "other.zip"), None);
    }

    #[test]
    fn version_order_is_numeric() {
        assert!(ver_gt("2.0.14", "2.0.9"));
        assert!(ver_gt("2.1", "2.0.14"));
        assert!(!ver_gt("2.0.14", "2.0.14"));
        assert!(!ver_gt("1.9.9", "2.0.0"));
    }

    #[test]
    fn arch_names_match_what_the_host_reports() {
        assert_eq!(arch_of(&json!({ "arch": "x86_64" })), "amd64");
        assert_eq!(arch_of(&json!({ "arch": "aarch64" })), "arm64");
        assert_eq!(arch_of(&json!({ "arch": "i686" })), "x86");
        assert_eq!(arch_of(&json!({ "arch": "" })), "");
    }

    #[test]
    fn a_release_without_this_arch_is_reported_as_unsupported() {
        let body: Value =
            serde_json::from_str(&release_json("teldrive-9.9.9-windows-amd64.zip", "v9.9.9"))
                .unwrap();
        assert!(parse_release(&body, "amd64", false).unwrap().is_some());
        assert!(parse_release(&body, "arm64", false).unwrap().is_none());

        let linux_body: Value =
            serde_json::from_str(&release_json("teldrive-9.9.9-linux-amd64.tar.gz", "v9.9.9"))
                .unwrap();
        let rel = parse_release(&linux_body, "amd64", true).unwrap().unwrap();
        assert_eq!(rel.zip, "teldrive-9.9.9-linux-amd64.tar.gz");
        assert!(parse_release(&linux_body, "arm64", true).unwrap().is_none());
    }

    #[test]
    fn a_body_without_a_tag_is_an_error() {
        let body = json!({ "message": "rate limited" });
        assert!(parse_release(&body, "amd64", false).is_err());
        assert!(parse_release(&body, "amd64", true).is_err());
    }

    #[test]
    fn on_update_without_kv_still_asks_for_it_first() {
        let rq = Rq {
            form: Value::Null,
            provided: Value::Null,
            state: Value::Null,
            now: Value::Null,
        };
        let out = on_update(1, &rq);
        let need = out
            .get("need")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        assert!(need.iter().any(|n| s(n.get("cap")) == "kv.get_all"));
        assert!(need.iter().any(|n| s(n.get("cap")) == "env.info"));
    }

    /// ops 里写回去的进程句柄（`{"proc":{"handle":"teldrive#9"}}`）。
    fn handles_in_ops(out: &Value) -> Vec<String> {
        fn walk(v: &Value, acc: &mut Vec<String>) {
            match v {
                Value::Object(m) => {
                    for (k, val) in m {
                        if k == "handle" {
                            if let Some(h) = val.as_str() {
                                if !h.is_empty() {
                                    acc.push(h.to_string());
                                }
                            }
                        }
                        walk(val, acc);
                    }
                }
                Value::Array(a) => {
                    for x in a {
                        walk(x, acc);
                    }
                }
                _ => {}
            }
        }
        let mut acc = Vec::new();
        if let Some(ops) = out.get("ops") {
            walk(ops, &mut acc);
        }
        acc
    }

    fn copy_calls(f: &Fake) -> usize {
        f.calls.iter().filter(|c| *c == "fs.copy").count()
    }

    #[test]
    fn a_rollback_that_restarted_the_old_version_keeps_its_handle() {
        let mut f = Fake::new();
        f.port_open = true;
        f.health_ok = false;
        let out = drive(&mut f, "update");
        assert_eq!(
            body_of(&out).get("lamp").and_then(|v| v.as_str()),
            Some("err")
        );
        let ops = format!("{:?}", out.get("ops"));
        assert!(
            !ops.contains(NEW_VER),
            "a failed upgrade must not write the new version: {ops}"
        );
        let hs = handles_in_ops(&out);
        assert!(
            !hs.is_empty(),
            "the restarted old process must keep its handle: {ops}"
        );

        // 拿这个句柄再升级一次：插件应该认得端口上的进程，而不是当成外来的。
        f.kv["proc"] = json!({ "handle": hs[0] });
        f.health_ok = true;
        let again = drive(&mut f, "update");
        assert_eq!(
            body_of(&again).get("lamp").and_then(|v| v.as_str()),
            Some("ok"),
            "second run said: {}",
            status_of(&again)
        );
        assert!(status_of(&again).contains(NEW_VER));
    }

    #[test]
    fn a_process_that_will_not_stop_is_reported_as_a_warning() {
        let mut f = Fake::new();
        f.port_open = false;
        f.running = false;
        f.stop_stopped = false;
        f.kv = json!({ "root": "C:\\data\\plugins\\teldrive", "port": 8080, "version": "2.0.0" });
        let out = drive(&mut f, "update");
        assert_eq!(
            body_of(&out).get("lamp").and_then(|v| v.as_str()),
            Some("warn"),
            "status was {}",
            status_of(&out)
        );
        assert!(
            status_of(&out).contains("没能恢复原来的运行状态"),
            "status was {}",
            status_of(&out)
        );
        // 进程还活着，句柄就得留着，否则用户点停止会被拒。
        let ops = format!("{:?}", out.get("ops"));
        assert!(
            !handles_in_ops(&out).is_empty(),
            "handle lost while the process still runs: {ops}"
        );
    }

    #[test]
    fn a_new_process_that_will_not_stop_blocks_the_restore() {
        let mut f = Fake::new();
        f.port_open = true;
        f.health_ok = false;
        // 停原进程成功（1 次），回滚时停新进程失败
        f.stop_true_times = 1;
        let out = drive(&mut f, "update");
        assert_eq!(
            body_of(&out).get("lamp").and_then(|v| v.as_str()),
            Some("err")
        );
        assert!(
            status_of(&out).contains("停不下来"),
            "status was {}",
            status_of(&out)
        );
        assert_eq!(
            copy_calls(&f),
            3,
            "备份、暂存、换新各一次；新进程没停下来，就不能有恢复那一次覆盖"
        );
        assert!(!format!("{:?}", out.get("ops")).contains(NEW_VER));
    }

    #[test]
    fn a_restore_that_does_not_match_the_backup_is_reported() {
        let mut f = Fake::new();
        f.port_open = true;
        f.health_ok = false;
        // 备份算出来是这个哈希，恢复后算出来却是 EXE：说明换回去的不是原来那个。
        f.bak_sha = "3".repeat(64);
        let out = drive(&mut f, "update");
        assert_eq!(
            body_of(&out).get("lamp").and_then(|v| v.as_str()),
            Some("err")
        );
        assert!(
            status_of(&out).contains("备份"),
            "status was {}",
            status_of(&out)
        );
        assert!(!format!("{:?}", out.get("ops")).contains(NEW_VER));
    }

    #[test]
    fn a_new_process_without_a_handle_is_reported_and_not_rolled_back() {
        let mut f = Fake::new();
        f.port_open = true;
        f.start_nohandle = true;
        let out = drive(&mut f, "update");
        assert_eq!(
            body_of(&out).get("lamp").and_then(|v| v.as_str()),
            Some("err")
        );
        assert!(
            status_of(&out).contains("句柄"),
            "status was {}",
            status_of(&out)
        );
        // 备份、解包暂存、换上新 exe：就这三次。再回滚就会起第二份进程抢端口。
        assert_eq!(copy_calls(&f), 3);
        assert!(
            !format!("{:?}", out.get("ops")).contains(NEW_VER),
            "nothing may be written while the live process is unattributed"
        );
        assert!(handles_in_ops(&out).is_empty());
    }

    /// 升级重启（以及回滚重启）都要沿用「随软件启停」：开关开着时不留下活口，
    /// 否则升级一次就绕过了用户的设置。
    #[test]
    fn the_toggle_governs_the_upgrade_and_rollback_restarts() {
        let mut on = Fake::new();
        on.port_open = true;
        drive_with(&mut on, "update", json!({ "follow_app": "true" }));
        assert!(
            !on.start_params.is_empty(),
            "升级要重启服务: {:?}",
            on.calls
        );
        assert!(
            on.start_params
                .iter()
                .all(|p| p.get("keep_on_exit").and_then(|v| v.as_bool()) == Some(false)),
            "开关开着时升级重启也不能留活口: {:?}",
            on.start_params
        );

        let mut off = Fake::new();
        off.port_open = true;
        drive_with(&mut off, "update", json!({ "follow_app": "false" }));
        assert!(
            off.start_params
                .iter()
                .all(|p| p.get("keep_on_exit").and_then(|v| v.as_bool()) == Some(true)),
            "开关关着时保持原来的行为: {:?}",
            off.start_params
        );

        let mut rb = Fake::new();
        rb.port_open = true;
        rb.health_ok = false;
        drive_with(&mut rb, "update", json!({ "follow_app": "true" }));
        assert!(
            rb.start_params.len() >= 2,
            "健康检查失败应回滚并重启旧版本: {:?}",
            rb.start_params
        );
        assert!(
            rb.start_params
                .iter()
                .all(|p| p.get("keep_on_exit").and_then(|v| v.as_bool()) == Some(false)),
            "回滚重启同样不能留活口: {:?}",
            rb.start_params
        );
    }

    // ---------------- 0.4.3：真实版本、零落盘检查、按 pid 核验停服 ----------------

    #[test]
    fn teldrive_version_output_is_parsed_in_the_shapes_upstream_uses() {
        assert_eq!(
            parse_teldrive_version("teldrive 2.0.14\n- commit: 1a2b3c4\n").as_deref(),
            Some("2.0.14")
        );
        assert_eq!(
            parse_teldrive_version("teldrive v2.0.19").as_deref(),
            Some("2.0.19")
        );
        assert_eq!(
            parse_teldrive_version("Version: 2.1.7").as_deref(),
            Some("2.1.7")
        );
        // 认不出来的输出宁可返回 None：版本号错了会拿旧包去覆盖盘上更新的 exe。
        assert_eq!(parse_teldrive_version("teldrive dev"), None);
        assert_eq!(parse_teldrive_version(""), None);
        assert_eq!(parse_teldrive_version("teldrive 2"), None);
    }

    #[test]
    fn a_check_uses_the_real_local_version_and_writes_nothing() {
        let mut f = Fake::new();
        f.version_out = "teldrive 2.0.19\n- commit: deadbeef\n".to_string();
        // 上游 9.9.9 比本机 2.0.19 新；kv 里记的是 2.0.0，不能被它带偏。
        let out = drive(&mut f, "check_update");
        let body = body_of(&out);
        assert_eq!(
            body.get("lamp").and_then(|v| v.as_str()),
            Some("ok"),
            "{}",
            status_of(&out)
        );
        assert_eq!(
            body.get("values")
                .and_then(|v| v.get("cur_version"))
                .and_then(|v| v.as_str()),
            Some("2.0.19")
        );
        assert!(status_of(&out).contains(NEW_VER));
        // 零落盘：下载、建目录、复制一个都不许出现。
        for cap in ["http.download", "fs.mkdir", "fs.remove", "fs.copy"] {
            assert!(!f.calls.iter().any(|c| c == cap), "{cap}: {:?}", f.calls);
        }
        // 写回的是真实版本，不是 kv 里的旧值。
        let ops = format!("{:?}", out.get("ops"));
        assert!(
            ops.contains("2.0.19"),
            "ops should record the detected version: {ops}"
        );
    }

    #[test]
    fn a_check_that_cannot_read_the_checksum_file_fills_every_placeholder() {
        let mut f = Fake::new();
        f.version_out = "teldrive 2.0.0".to_string();
        f.sums_fail = true;
        let out = drive(&mut f, "check_update");
        let status = status_of(&out);
        assert_eq!(
            body_of(&out).get("lamp").and_then(|v| v.as_str()),
            Some("warn")
        );
        assert!(
            !status.contains("{1}"),
            "status still has a placeholder: {status}"
        );
        assert!(status.contains("模拟超时"), "status was {status}");
    }

    #[test]
    fn a_check_on_an_undeployed_machine_says_so_without_probing() {
        let mut f = Fake::new();
        f.kv = json!({ "root": "", "port": 8080 });
        let out = drive(&mut f, "check_update");
        assert_eq!(
            body_of(&out).get("lamp").and_then(|v| v.as_str()),
            Some("err")
        );
        assert!(
            status_of(&out).contains("部署"),
            "status was {}",
            status_of(&out)
        );
        // 只问了上游是什么：没有去探测一个不存在的 exe，也没有碰文件。
        assert!(!f.calls.iter().any(|c| c == "proc.run"), "{:?}", f.calls);
        assert!(
            !f.calls.iter().any(|c| c == "http.download"),
            "{:?}",
            f.calls
        );
    }

    #[test]
    fn an_upgrade_stops_a_leftover_process_by_verified_pid_and_keeps_the_new_one() {
        let mut f = Fake::new();
        f.port_open = true;
        f.running = false;
        // RCGUI 重启过：句柄没了，只剩上次记下的 pid。
        f.kv = json!({ "root": "C:\\data\\plugins\\teldrive", "port": 8080,
                       "version": "2.0.0", "proc": { "pid": 4711 } });
        let out = drive(&mut f, "update");
        assert_eq!(
            body_of(&out).get("lamp").and_then(|v| v.as_str()),
            Some("ok"),
            "{}",
            status_of(&out)
        );
        // 停残留进程走的是「先核对映像路径」的 proc.run，不是直接 taskkill。
        assert!(f.calls.iter().any(|c| c == "proc.run"), "{:?}", f.calls);
        // 新进程的句柄和 pid 一起写回：下次 RCGUI 重启后「停止」还停得掉。
        let ops = format!("{:?}", out.get("ops"));
        assert!(ops.contains("4343"), "new pid lost: {ops}");
        assert!(!handles_in_ops(&out).is_empty(), "handle lost: {ops}");
    }

    #[test]
    fn an_upgrade_refuses_when_the_recorded_pid_is_not_our_exe() {
        let mut f = Fake::new();
        f.port_open = true;
        f.running = false;
        f.kill_out = "SKIP".to_string();
        f.kv = json!({ "root": "C:\\data\\plugins\\teldrive", "port": 8080,
                       "version": "2.0.0", "proc": { "pid": 4711 } });
        let out = drive(&mut f, "update");
        assert_eq!(
            body_of(&out).get("lamp").and_then(|v| v.as_str()),
            Some("err"),
            "{}",
            status_of(&out)
        );
        // 只做了暂存与备份那两次复制：exe 一动没动。
        assert_eq!(copy_calls(&f), 2, "{:?}", f.calls);
        assert!(!format!("{:?}", out.get("ops")).contains(NEW_VER));
    }

    #[test]
    fn an_upgrade_is_skipped_when_the_local_exe_is_already_that_version() {
        let mut f = Fake::new();
        f.port_open = true;
        f.version_out = format!("teldrive {NEW_VER}\n- commit: abc\n");
        f.kv = json!({ "root": "C:\\data\\plugins\\teldrive", "port": 8080,
                       "version": "2.0.0", "proc": { "handle": "teldrive#1" } });
        let out = drive(&mut f, "update");
        assert_eq!(
            body_of(&out).get("lamp").and_then(|v| v.as_str()),
            Some("ok"),
            "{}",
            status_of(&out)
        );
        assert!(status_of(&out).contains(NEW_VER));
        assert!(
            !f.calls.iter().any(|c| c == "http.download"),
            "{:?}",
            f.calls
        );
        assert!(!f.calls.iter().any(|c| c == "fs.copy"), "{:?}", f.calls);
    }

    #[test]
    fn an_up_to_date_check_stays_green_even_when_the_checksum_file_times_out() {
        let mut f = Fake::new();
        // 本机就是上游最新版；校验文件超时不该变成「没有可信校验、装不了」。
        f.kv = json!({ "root": "C:\\data\\plugins\\teldrive", "port": 8080,
                       "version": "9.9.9", "proc": { "handle": "teldrive#1" } });
        f.sums_fail = true;
        let out = drive(&mut f, "check_update");
        assert_eq!(
            body_of(&out).get("lamp").and_then(|v| v.as_str()),
            Some("ok"),
            "{}",
            status_of(&out)
        );
        assert_eq!(
            body_of(&out)
                .get("toast")
                .and_then(|v| v.get("level"))
                .and_then(|v| v.as_str()),
            Some("info")
        );
        assert!(status_of(&out).contains("已是最新"), "{}", status_of(&out));
        // 没有可装的包就不留可信标记，升级按钮仍是灰的。
        assert_eq!(
            body_of(&out)
                .get("enabled")
                .and_then(|v| v.get("update"))
                .and_then(|v| v.as_bool()),
            Some(false)
        );
        let op = out
            .get("ops")
            .and_then(|v| v.get(0))
            .cloned()
            .unwrap_or(Value::Null);
        let trusted = op
            .get("value")
            .and_then(|v| v.get("upd"))
            .and_then(|v| v.get("trusted"))
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        assert!(!trusted, "no trusted flag without a package");
    }

    #[test]
    fn a_check_names_the_http_status_when_the_checksum_file_is_not_200() {
        let mut f = Fake::new();
        f.version_out = "teldrive 2.0.0".to_string();
        f.sums_status = 404;
        let out = drive(&mut f, "check_update");
        assert_eq!(
            body_of(&out).get("lamp").and_then(|v| v.as_str()),
            Some("warn")
        );
        assert!(status_of(&out).contains("404"), "{}", status_of(&out));
    }

    #[test]
    fn an_upgrade_writes_the_detected_version_back_when_already_latest() {
        let mut f = Fake::new();
        f.port_open = true;
        f.version_out = format!("teldrive {NEW_VER}\n- commit: abc\n");
        f.kv = json!({ "root": "C:\\data\\plugins\\teldrive", "port": 8080,
                       "version": "2.0.0", "proc": { "handle": "teldrive#1" } });
        let out = drive(&mut f, "update");
        assert_eq!(
            body_of(&out).get("lamp").and_then(|v| v.as_str()),
            Some("ok"),
            "{}",
            status_of(&out)
        );
        // 刷新面板后版本不该回退成 kv 里的旧值，检查时间也要记下。
        let ops = format!("{:?}", out.get("ops"));
        assert!(ops.contains(NEW_VER), "version not written back: {ops}");
        assert!(ops.contains("checked_unix"), "check time lost: {ops}");
        let values = body_of(&out).get("values").cloned().unwrap_or(Value::Null);
        assert_eq!(
            values.get("deployed_version").and_then(|v| v.as_str()),
            Some(NEW_VER)
        );
    }

    #[test]
    fn an_upgrade_reads_the_checksum_file_in_memory() {
        let mut f = Fake::new();
        f.port_open = true;
        let out = drive(&mut f, "update");
        assert_eq!(
            body_of(&out).get("lamp").and_then(|v| v.as_str()),
            Some("ok"),
            "{}",
            status_of(&out)
        );
        // 校验文件走 http.text：不再下载到 tmp、也不再读回磁盘。
        assert!(f.calls.iter().any(|c| c == "http.text"), "{:?}", f.calls);
        assert!(
            !f.calls.iter().any(|c| c == "fs.read_text"),
            "{:?}",
            f.calls
        );
        assert_eq!(
            f.calls.iter().filter(|c| *c == "http.download").count(),
            1,
            "only the zip is downloaded: {:?}",
            f.calls
        );
    }

    // ---------------- 停止态 + 便携库：临时起库做健康检查，收尾必须停掉 ----------------

    /// 便携库的 kv：`mode == "portable"` 才会在升级时探库端口、临时起库。
    fn portable_kv() -> Value {
        json!({ "root": "C:\\data\\plugins\\teldrive", "port": 8080,
                "mode": "portable", "pgport": 5432, "version": "2.0.14",
                "proc": { "handle": "teldrive#1" },
                "upd": { "latest": NEW_VER, "trusted": true, "sha256": SUM } })
    }

    #[test]
    fn a_stopped_portable_service_starts_temp_pg_for_health_and_stops_both() {
        let mut f = Fake::new();
        f.kv = portable_kv();
        // 现场：点过「停止」之后 teldrive 和便携库都是停的。
        f.port_open = false;
        f.pg_open = false;
        f.running = false;
        let (out, rounds) = drive_rounds(&mut f, "update", json!({}));
        assert_eq!(
            body_of(&out).get("lamp").and_then(|v| v.as_str()),
            Some("ok"),
            "{}",
            status_of(&out)
        );
        assert!(rounds <= 16, "took {rounds} rounds");
        // 起过临时库，且是 keep_on_exit=false（它只是给健康检查用的）。
        assert_eq!(f.pg_starts, 1, "the temp database must be started once");
        let pg_start = f
            .start_params
            .iter()
            .find(|p| s(p.get("program")).ends_with("postgres.exe"))
            .expect("a postgres start")
            .clone();
        assert_eq!(
            pg_start.get("keep_on_exit").and_then(|v| v.as_bool()),
            Some(false)
        );
        // 库端口真的等到了（不是靠 net.port_open 探一次就下结论）。
        assert!(
            f.calls.iter().any(|c| c == "proc.run"),
            "the port wait must run: {:?}",
            f.calls
        );
        // 收尾：teldrive 与临时库都被停掉。
        assert_eq!(f.pg_stops, 1, "the temp database must be stopped once");
        assert!(
            f.states
                .iter()
                .any(|s| s.get("step").and_then(|v| v.as_str()) == Some("cleanstop")),
            "cleanstop step must be reached"
        );
        // bin 里那两个大文件必须清掉，不能永久残留 ~180 MB。
        let clean_step = f
            .states
            .iter()
            .find(|s| s.get("step").and_then(|v| v.as_str()) == Some("clean"))
            .cloned()
            .expect("clean step");
        let plan = Plan::of(clean_step.get("plan").unwrap_or(&Value::Null));
        assert!(plan.stage.ends_with("teldrive.new.exe"), "{:?}", plan.stage);
        assert!(plan.bak.ends_with("teldrive.exe.bak"), "{:?}", plan.bak);
        assert!(
            !plan.temp_pg_left,
            "a stopped temp database must be reported as stopped"
        );
        // 版本更新到新版，且没有残留的库句柄。
        let ops = format!("{:?}", out.get("ops"));
        assert!(ops.contains(NEW_VER), "version not written: {ops}");
        assert!(
            ops.contains("pgproc") && ops.contains("Null"),
            "the temp database handle must be cleared: {ops}"
        );
    }

    #[test]
    fn a_stopped_portable_service_stops_temp_pg_on_rollback() {
        let mut f = Fake::new();
        f.kv = portable_kv();
        f.port_open = false;
        f.pg_open = false;
        f.running = false;
        f.health_ok = false;
        let (out, rounds) = drive_rounds(&mut f, "update", json!({}));
        let body = body_of(&out);
        assert_eq!(body.get("lamp").and_then(|v| v.as_str()), Some("err"));
        assert!(rounds <= 16, "took {rounds} rounds");
        assert_eq!(f.pg_starts, 1);
        assert_eq!(f.pg_stops, 1, "the temp database must not be left behind");
        // 回滚必须弹红色 toast（0.4.3 这里什么都没有，用户以为点了没反应）。
        assert_eq!(
            body.get("toast")
                .and_then(|v| v.get("level"))
                .and_then(|v| v.as_str()),
            Some("err"),
            "a rollback must tell the user"
        );
        // 版本号回填升级前那个，latest 是新版。
        let values = body.get("values").cloned().unwrap_or(Value::Null);
        assert_eq!(
            values.get("cur_version").and_then(|v| v.as_str()),
            Some("2.0.14"),
            "a failed upgrade must not claim the new version"
        );
        assert_eq!(
            values.get("deployed_version").and_then(|v| v.as_str()),
            Some("2.0.14")
        );
        assert_eq!(
            values.get("latest_version").and_then(|v| v.as_str()),
            Some(NEW_VER)
        );
        // 升级按钮不能被置灰，用户可以立刻重试。
        assert_eq!(
            body.get("enabled")
                .and_then(|v| v.get("update"))
                .and_then(|v| v.as_bool()),
            Some(true)
        );
        // `upd` 不许被清空，否则宿主读不到 trusted 会把按钮变灰。
        let ops = format!("{:?}", out.get("ops"));
        assert!(
            ops.contains("trusted"),
            "the check result must be kept: {ops}"
        );
        // `version` 不能被写成新版：升级没成，盘上还是旧 exe。
        let written = kv_set_value(&out);
        assert_ne!(
            written.get("version").and_then(|v| v.as_str()),
            Some(NEW_VER),
            "a rollback must not write the new version: {written}"
        );
    }

    #[test]
    fn a_portable_service_that_cannot_start_the_database_rolls_back_and_cleans_up() {
        // 情形 B：临时库根本起不来 —— 不该白起一次新版 teldrive，直接回滚。
        let mut f = Fake::new();
        f.kv = portable_kv();
        f.port_open = false;
        f.pg_open = false;
        f.running = false;
        f.pg_start_fails = true;
        let (out, rounds) = drive_rounds(&mut f, "update", json!({}));
        let body = body_of(&out);
        assert_eq!(body.get("lamp").and_then(|v| v.as_str()), Some("err"));
        assert!(rounds <= 16, "took {rounds} rounds");
        assert_eq!(
            body.get("toast")
                .and_then(|v| v.get("level"))
                .and_then(|v| v.as_str()),
            Some("err")
        );
        // 库没起来就没有库可停，但新版 teldrive 一次都不该起。
        assert_eq!(f.pg_stops, 0);
        assert!(
            !f.start_params
                .iter()
                .any(|p| s(p.get("program")).ends_with("teldrive.exe")),
            "the new teldrive must not start without a database"
        );
        let values = body.get("values").cloned().unwrap_or(Value::Null);
        assert_eq!(
            values.get("cur_version").and_then(|v| v.as_str()),
            Some("2.0.14")
        );
    }

    #[test]
    fn a_portable_service_whose_port_never_opens_rolls_back_and_stops_the_temp_database() {
        // 情形 C：库进程起来了，端口却一直等不到 —— 必须回滚并停掉那个库。
        let mut f = Fake::new();
        f.kv = portable_kv();
        f.port_open = false;
        f.pg_open = false;
        f.running = false;
        f.pg_ready = false;
        let (out, rounds) = drive_rounds(&mut f, "update", json!({}));
        assert_eq!(
            body_of(&out).get("lamp").and_then(|v| v.as_str()),
            Some("err")
        );
        assert!(rounds <= 16, "took {rounds} rounds");
        assert_eq!(f.pg_starts, 1);
        assert_eq!(f.pg_stops, 1, "the started database must be stopped");
        assert!(
            !f.start_params
                .iter()
                .any(|p| s(p.get("program")).ends_with("teldrive.exe")),
            "no point starting teldrive against a closed database"
        );
        // 端口等不到的原因（PG_TIMEOUT）要出现在给用户看的文案里。
        let msg = s(body_of(&out).get("toast").and_then(|t| t.get("message")));
        assert!(
            msg.contains("PG_TIMEOUT"),
            "the timeout reason must be shown: {msg}"
        );
    }

    /// 宿主超时把 `pgwait` 杀掉时，`provided.pgwait` 只有 `{"_error": "..."}`、
    /// 没有 stdout。回滚文案里的原因必须取这个 `_error`，不能是空串。
    #[test]
    fn a_pg_wait_killed_by_the_host_is_reported_as_the_reason() {
        let mut f = Fake::new();
        f.kv = portable_kv();
        f.port_open = false;
        f.pg_open = false;
        f.running = false;
        f.pg_wait_error = true;
        let (out, rounds) = drive_rounds(&mut f, "update", json!({}));
        let body = body_of(&out);
        assert_eq!(body.get("lamp").and_then(|v| v.as_str()), Some("err"));
        assert!(rounds <= 16, "took {rounds} rounds");
        let msg = s(body.get("toast").and_then(|t| t.get("message")));
        assert!(!msg.trim().is_empty(), "the reason must not be empty");
        assert!(
            msg.contains("超时"),
            "the host error must be the reason: {msg}"
        );
        assert!(!msg.contains("{0}"), "no placeholder may be left: {msg}");
        // 库进程已经起来了：回滚必须把它停掉（升级前服务是停的）。
        assert_eq!(f.pg_starts, 1);
        assert_eq!(f.pg_stops, 1, "the started database must be stopped");
        assert!(
            !f.start_params
                .iter()
                .any(|p| s(p.get("program")).ends_with("teldrive.exe")),
            "no teldrive may start when the database port never became ready"
        );
    }

    /// 升级前服务在跑、库端口探测却没通（库其实还活着）：`swapped` 步会临时补起库，
    /// 回滚后还要靠它把旧版 `teldrive.exe` 拉起来 —— 回滚绝不能停掉它。
    #[test]
    fn a_running_portable_service_keeps_the_temp_database_for_the_rollback_restart() {
        let mut f = Fake::new();
        f.kv = portable_kv();
        f.port_open = true;
        f.pg_open = false;
        f.running = true;
        f.health_ok = false;
        let (out, rounds) = drive_rounds(&mut f, "update", json!({}));
        let body = body_of(&out);
        assert_eq!(body.get("lamp").and_then(|v| v.as_str()), Some("err"));
        assert!(rounds <= 16, "took {rounds} rounds");
        assert_eq!(f.pg_starts, 1, "the temp database must be started once");
        assert_eq!(
            f.pg_stops, 0,
            "the database must stay up for the rolled-back old version"
        );
        assert!(f.pg_open, "the database is still serving");
        // 旧版被重新拉起：起过两次 teldrive（新版一次 + 回滚重启旧版一次）。
        let td_starts = f
            .start_params
            .iter()
            .filter(|p| s(p.get("program")).ends_with("teldrive.exe"))
            .count();
        assert_eq!(
            td_starts, 2,
            "the old version must be restarted after rollback"
        );
        // 库句柄与 pid 写回 pgproc，之后点「停止」还收得掉它。
        let written = kv_set_value(&out);
        let pgproc = written.get("pgproc").cloned().unwrap_or(Value::Null);
        assert_eq!(pgproc.get("handle").and_then(|v| v.as_str()), Some("pg#9"));
        assert_eq!(
            pgproc.get("pid").and_then(|v| v.as_u64()),
            Some(5433),
            "the database pid must be kept with the handle"
        );
        assert_eq!(
            body.get("toast")
                .and_then(|v| v.get("level"))
                .and_then(|v| v.as_str()),
            Some("err")
        );
    }

    #[test]
    fn a_running_portable_service_reuses_open_pg_without_starting_a_second_pg() {
        let mut f = Fake::new();
        f.kv = portable_kv();
        // 服务与库都在跑：升级只该重启 teldrive，绝不起第二个 postgres。
        f.port_open = true;
        f.pg_open = true;
        f.running = true;
        let (out, rounds) = drive_rounds(&mut f, "update", json!({}));
        assert_eq!(
            body_of(&out).get("lamp").and_then(|v| v.as_str()),
            Some("ok"),
            "{}",
            status_of(&out)
        );
        assert!(rounds <= 16, "took {rounds} rounds");
        assert_eq!(f.pg_starts, 0, "an open database must be reused as is");
        assert_eq!(f.pg_stops, 0, "and must not be stopped");
        // 升级前就在跑，收尾不该把它停掉。
        assert!(
            !f.states
                .iter()
                .any(|s| s.get("step").and_then(|v| v.as_str()) == Some("cleanstop")),
            "a running service must keep running"
        );
    }

    /// 升级成功之后，bin 里的暂存文件与备份必须一起删掉，否则每次升级留 180 MB。
    #[test]
    fn a_finished_upgrade_removes_the_staged_exe_and_the_backup() {
        let mut f = Fake::new();
        f.port_open = true;
        let out = drive(&mut f, "update");
        assert_eq!(
            body_of(&out).get("lamp").and_then(|v| v.as_str()),
            Some("ok"),
            "{}",
            status_of(&out)
        );
        // clean 那一轮的 need 里必须出现这两个删除。
        assert!(
            f.tags.iter().any(|t| t == "fs.remove/rmstage"),
            "the staged exe must be removed: {:?}",
            f.tags
        );
        assert!(
            f.tags.iter().any(|t| t == "fs.remove/rmbak"),
            "the backup must be removed: {:?}",
            f.tags
        );
        let removes = f.calls.iter().filter(|c| *c == "fs.remove").count();
        assert!(
            removes >= 4,
            "zip, unpack, staged exe and backup must all be removed, saw {removes}"
        );
    }
}
