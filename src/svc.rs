// teldrive 服务的启停与状态。
//
// 三件事：看 `bin\teldrive.exe` 在不在、用它和已有的 `config.yaml` 起一个
// 进程（日志追加到 `logs\teldrive.log`）、把它停掉。
// 未启用随软件启停时，关闭 RCGUI 后进程仍会存活，而宿主
// 一重启进程表就空了，只有端口能说明真实状态；句柄和 pid 只用来停止。

use crate::deploy::TELDRIVE_VER;
use crate::i18n::{f, t};
use crate::paths::Paths;
use crate::proto::*;
use crate::store::with_qr;
use serde_json::{json, Value};

const DEFAULT_PORT: u16 = 8080;

/// 「随软件启停」：开着时 teldrive 与便携库由宿主在 RCGUI 退出时一起收掉。
///
/// 开关是宿主持久化的表单字段（勾选框落盘成 `"true"`/`"false"`），每轮调用都会
/// 通过 `params.form` 带进来，所以这里每轮重读，不往插件 state 里塞。
fn follow_app(form: &Value) -> bool {
    fbool(form, "follow_app")
}

/// kv 里记的部署根目录与端口。没部署过时 root 是空串，`Paths` 也就不用当真。
fn ctx(kv: &Value) -> (Paths, u16) {
    let st = kv_state(kv);
    let root = s(st.get("root"));
    let port = st
        .get("port")
        .and_then(|v| v.as_u64())
        .unwrap_or(DEFAULT_PORT as u64) as u16;
    (Paths::new(&root), port)
}

/// teldrive 进程在宿主进程表里的句柄。句柄随宿主重启就失效，只能用来「当场」停。
pub(crate) fn handle_of(kv: &Value) -> String {
    s(kv_state(kv).get("proc").and_then(|p| p.get("handle")))
}

/// 便携数据库进程的句柄。用外部数据库时这里是空的。
fn pg_handle_of(kv: &Value) -> String {
    s(kv_state(kv).get("pgproc").and_then(|p| p.get("handle")))
}

/// `net.port_open` 的结果。没拿到就当端口没开。
fn open_of(provided: &Value, key: &str) -> bool {
    got(provided, key)
        .get("open")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}

/// kv 里记下的 pid。宿主重启后句柄全失效，只剩它能用来结束残留进程。
fn pid_of(kv: &Value, key: &str) -> u64 {
    kv_state(kv)
        .get(key)
        .and_then(|p| p.get("pid"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0)
}

/// 便携数据库的端口。部署时记进 kv，没记就按 PostgreSQL 的默认值。
pub(crate) fn pg_port_of(kv: &Value) -> u16 {
    kv_state(kv)
        .get("pgport")
        .and_then(|v| v.as_u64())
        .unwrap_or(5432) as u16
}

/// 是不是用本插件自己拉起的便携 PostgreSQL。外部数据库、以及「自动」选到本机
/// 已有 PostgreSQL 的部署，都不归本插件启停，升级流程也不许去碰它。
pub(crate) fn uses_portable_db(kv: &Value) -> bool {
    s(kv_state(kv).get("mode")) == "portable"
}

/// `proc.stop` 是否真的停掉了那个进程。
///
/// 句柄是宿主进程表里的东西：RCGUI 一重启，旧的 handle 就查不到了，宿主这时
/// 要么回 `{stopped:false}`，要么直接给 `_error`。两种都说明句柄已经没用，
/// 调用方必须回退到按路径核验的兜底停服，否则「停止」永远停不掉。
pub(crate) fn stopped_of(provided: &Value, key: &str) -> bool {
    if got_err(provided, key).is_some() {
        return false;
    }
    got(provided, key).get("stopped").and_then(|v| v.as_bool()) == Some(true)
}

/// 短暂等待（没有 sleep 能力时的跨平台实现）：
/// Linux 用 `sleep <secs>`，Windows 用 `ping.exe -n <secs+1> 127.0.0.1`。
pub(crate) fn delay_need(key: &str, p: &Paths, secs: u64) -> Value {
    let secs = secs.max(1);
    let timeout_ms = (secs + 3) * 1000;
    if p.unix {
        need_item(
            "proc.run",
            key,
            json!({
                "program": "sleep",
                "args": [secs.to_string()],
                "timeout_ms": timeout_ms,
            }),
        )
    } else {
        need_item(
            "proc.run",
            key,
            json!({
                "program": "ping.exe",
                "args": ["-n", (secs + 1).to_string(), "127.0.0.1"],
                "timeout_ms": timeout_ms,
            }),
        )
    }
}

/// 兜底停服脚本里「按 pid + 路径核验停 teldrive」的那一段（Windows PowerShell）。
///
/// 用 `@@..@@` 占位而不是 `format!`：脚本里全是 PowerShell 的 `{}` 与 `$`，
/// 走 `format!` 就得把每个大括号都写成两个，改一行脚本要数一遍括号。
/// 占位符只有本文件会填，且填的都是已经 `ps_quote` 过的路径与数字。
/// 注释一律用英文：这段脚本会经宿主命令行传进 powershell.exe，少一层编码问题。
const STOP_TD_SCRIPT: &str = r#"$td = @@TD@@
$tpid = @@TPID@@
$hit = @()
# The pid was recorded by a previous RCGUI session and may have been reused,
# so verify the image path before touching it.
if ($tpid -gt 0) {
  $one = Get-CimInstance Win32_Process -Filter "ProcessId=$tpid" -ErrorAction SilentlyContinue
  if ($one -and ($one.ExecutablePath -ieq $td)) { $hit += [int]$one.ProcessId }
}
# Then sweep every process of that exact image. Only a bare command line or one
# carrying config.yaml is the service itself; short probes such as
# `teldrive.exe version` are left alone.
Get-CimInstance Win32_Process -Filter "Name='teldrive.exe'" -ErrorAction SilentlyContinue | ForEach-Object {
  if ($_.ExecutablePath -ieq $td) {
    $c = $_.CommandLine
    if (($c -eq $null) -or ($c -eq '') -or ($c -like '*config.yaml*')) {
      if ($hit -notcontains [int]$_.ProcessId) { $hit += [int]$_.ProcessId }
    }
  }
}
foreach ($procId in $hit) { taskkill.exe /PID $procId /T /F *> $null }
if ($hit.Count -gt 0) { 'TD=KILLED ' + ($hit -join ',') } else { 'TD=SKIP' }
"#;

/// 兜底停服脚本里「停便携 PostgreSQL」的那一段。
///
/// 先让 `pg_ctl` 走一次正常关闭（数据要落盘），再清掉剩下的 postmaster 与
/// `--forkchild` 工作进程。两处都只认本插件 `pg\pgsql\bin\postgres.exe`，
/// 系统里别的 PostgreSQL 一概不碰。
const STOP_PG_SCRIPT: &str = r#"$pg = @@PG@@
$data = @@DATA@@
$ctl = @@CTL@@
$gpid = @@GPID@@
$hit = @()
# Ask pg_ctl for a clean shutdown first so the data directory is flushed.
if ((Test-Path -LiteralPath $ctl) -and (Test-Path -LiteralPath (Join-Path $data 'PG_VERSION'))) {
  & $ctl -D $data stop -m fast -t 8 *> $null
}
if ($gpid -gt 0) {
  $one = Get-CimInstance Win32_Process -Filter "ProcessId=$gpid" -ErrorAction SilentlyContinue
  if ($one -and ($one.ExecutablePath -ieq $pg)) { $hit += [int]$one.ProcessId }
}
# Whatever survives (postmaster or --forkchild workers) is that same image only.
Get-CimInstance Win32_Process -Filter "Name='postgres.exe'" -ErrorAction SilentlyContinue | ForEach-Object {
  if ($_.ExecutablePath -ieq $pg) {
    if ($hit -notcontains [int]$_.ProcessId) { $hit += [int]$_.ProcessId }
  }
}
foreach ($procId in $hit) { taskkill.exe /PID $procId /T /F *> $null }
if ($hit.Count -gt 0) { 'PG=KILLED ' + ($hit -join ',') } else { 'PG=SKIP' }
"#;

/// 「按本插件路径核验停服」的 PowerShell 脚本。
///
/// 句柄丢了之后唯一可靠的依据是映像路径，所以脚本里每个判断都落在
/// `ExecutablePath -ieq <本插件那一个 exe>` 上：别的目录里的同名程序、别的
/// 程序一概不碰。路径为空时（还没部署）调用方不会走到这里。
///
/// 顺序是 teldrive 先、便携库后：反过来的话 teldrive 会一边报连不上库一边退出。
fn stop_all_script(kv: &Value, p: &Paths, stop_td: bool, stop_pg: bool) -> String {
    let mut out = String::from("$ProgressPreference = 'SilentlyContinue'\n");
    if stop_td {
        let exe = crate::cfg::ps_quote(&p.teldrive_exe());
        let pid = pid_of(kv, "proc").to_string();
        let part = STOP_TD_SCRIPT
            .replace("@@TD@@", &exe)
            .replace("@@TPID@@", &pid);
        out.push_str(&part);
    }
    if stop_pg {
        let exe = crate::cfg::ps_quote(&p.pg_exe());
        let data = crate::cfg::ps_quote(&p.pgdata);
        let ctl = crate::cfg::ps_quote(&format!("{}\\pg_ctl.exe", p.pg_bin()));
        let pid = pid_of(kv, "pgproc").to_string();
        let part = STOP_PG_SCRIPT
            .replace("@@PG@@", &exe)
            .replace("@@DATA@@", &data)
            .replace("@@CTL@@", &ctl)
            .replace("@@GPID@@", &pid);
        out.push_str(&part);
    }
    out
}

/// 兜底停服脚本（Linux POSIX sh）：只认 `/proc/<pid>/exe` 指向本插件 `bin/teldrive` 的进程。
const STOP_TD_SH: &str = r#"TD=$(readlink -f @@TD@@ 2>/dev/null || printf '%s' @@TD@@)
TPID=@@TPID@@
HIT=""
add_hit() {
  case " $HIT " in *" $1 "*) ;; *) HIT="$HIT $1" ;; esac
}
if [ "$TPID" -gt 0 ] 2>/dev/null; then
  EXE=$(readlink -f "/proc/$TPID/exe" 2>/dev/null || true)
  if [ "$EXE" = "$TD" ]; then add_hit "$TPID"; fi
fi
for d in /proc/[0-9]*; do
  pid=${d#/proc/}
  EXE=$(readlink -f "$d/exe" 2>/dev/null || true)
  if [ "$EXE" = "$TD" ]; then
    CMD=$(tr '\0' ' ' < "$d/cmdline" 2>/dev/null || true)
    case "$CMD" in
      ""|*config.yaml*) add_hit "$pid" ;;
    esac
  fi
done
if [ -n "$HIT" ]; then
  for pid in $HIT; do kill -TERM "$pid" 2>/dev/null || true; done
  sleep 1
  for pid in $HIT; do kill -KILL "$pid" 2>/dev/null || true; done
  echo "TD=KILLED $(echo $HIT | tr ' ' ',')"
else
  echo "TD=SKIP"
fi
"#;

/// 兜底停服脚本（Linux POSIX sh）：先 `pg_ctl stop -m fast`，再核验 `/proc/<pid>/exe` == 本插件 `postgres`。
const STOP_PG_SH: &str = r#"PG=$(readlink -f @@PG@@ 2>/dev/null || printf '%s' @@PG@@)
DATA=@@DATA@@
CTL=@@CTL@@
GPID=@@GPID@@
HIT=""
add_hit() {
  case " $HIT " in *" $1 "*) ;; *) HIT="$HIT $1" ;; esac
}
if [ -x "$CTL" ] && [ -f "$DATA/PG_VERSION" ]; then
  "$CTL" -D "$DATA" stop -m fast -t 8 >/dev/null 2>&1 || true
fi
if [ "$GPID" -gt 0 ] 2>/dev/null; then
  EXE=$(readlink -f "/proc/$GPID/exe" 2>/dev/null || true)
  if [ "$EXE" = "$PG" ]; then add_hit "$GPID"; fi
fi
for d in /proc/[0-9]*; do
  pid=${d#/proc/}
  EXE=$(readlink -f "$d/exe" 2>/dev/null || true)
  if [ "$EXE" = "$PG" ]; then add_hit "$pid"; fi
done
if [ -n "$HIT" ]; then
  for pid in $HIT; do kill -TERM "$pid" 2>/dev/null || true; done
  sleep 1
  for pid in $HIT; do kill -KILL "$pid" 2>/dev/null || true; done
  echo "PG=KILLED $(echo $HIT | tr ' ' ',')"
else
  echo "PG=SKIP"
fi
"#;

fn stop_all_script_sh(kv: &Value, p: &Paths, stop_td: bool, stop_pg: bool) -> String {
    let mut out = String::new();
    if stop_td {
        let exe = crate::cfg::sh_quote(&p.teldrive_exe());
        let pid = pid_of(kv, "proc").to_string();
        let part = STOP_TD_SH
            .replace("@@TD@@", &exe)
            .replace("@@TPID@@", &pid);
        out.push_str(&part);
    }
    if stop_pg {
        let exe = crate::cfg::sh_quote(&p.pg_exe());
        let data = crate::cfg::sh_quote(&p.pgdata);
        let ctl = crate::cfg::sh_quote(&p.pg_ctl_exe());
        let pid = pid_of(kv, "pgproc").to_string();
        let part = STOP_PG_SH
            .replace("@@PG@@", &exe)
            .replace("@@DATA@@", &data)
            .replace("@@CTL@@", &ctl)
            .replace("@@GPID@@", &pid);
        out.push_str(&part);
    }
    out
}

/// 兜底停服：按路径核验停掉本插件的 teldrive（必要时连便携库）。
fn stop_all_fallback_need(kv: &Value, p: &Paths, stop_td: bool, stop_pg: bool) -> Value {
    if p.unix {
        return need_item(
            "proc.run",
            "fallback",
            json!({
                "program": "sh",
                "args": ["-c", stop_all_script_sh(kv, p, stop_td, stop_pg)],
                "timeout_ms": 20000,
                "log": p.log_file,
            }),
        );
    }
    need_item(
        "proc.run",
        "fallback",
        json!({
            "program": "powershell.exe",
            "args": [
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                stop_all_script(kv, p, stop_td, stop_pg)
            ],
            "timeout_ms": 20000,
            "log": p.log_file,
        }),
    )
}

/// 只停 teldrive 的兜底停服，供改完配置后重启（`on_proxy_apply`）复用。
///
/// 根目录为空时返回 None：`ExecutablePath -ieq ''` 会匹配到一切，绝不能发出去。
pub(crate) fn stop_teldrive_fallback_need(kv: &Value, p: &Paths) -> Option<Value> {
    if p.root.is_empty() {
        return None;
    }
    Some(stop_all_fallback_need(kv, p, true, false))
}

/// 端口复核：teldrive 的，以及便携库的（用外部库时不问）。结论在 `verify` 步。
fn probe_need(id: u64, kv: &Value, port: u16, tries: u64) -> Value {
    let mut list = vec![need_item(
        "net.port_open",
        "topen",
        json!({ "port": port, "timeout_ms": 1200 }),
    )];
    if uses_portable_db(kv) {
        list.push(need_item(
            "net.port_open",
            "pgopen",
            json!({ "port": pg_port_of(kv), "timeout_ms": 800 }),
        ));
    }
    need(
        id,
        json!({ "step": "verify", "kv": kv, "port": port, "tries": tries }),
        list,
    )
}

/// 一次 `action:"state"`（含 on_start 的静默探测）的完整面板。
///
/// `pg_open` 是便携数据库端口的状态；用外部数据库时传 false，那一行检查不显示。
fn panel(kv: &Value, port: u16, exe: bool, cfg: bool, running: bool, pg_open: bool) -> Value {
    // 只为在 checks 里显示文件路径；ctx 只读 kv，重复调用没有副作用。
    let (p, _) = ctx(kv);
    let exe_file = p.teldrive_exe();
    let cfg_file = p.cfg;
    let status = if !exe {
        t("svc.not_deployed")
    } else if !cfg {
        f(&t("env.status.partial"), &["config.yaml"])
    } else if running {
        f(&t("svc.running"), &[&port.to_string()])
    } else {
        t("svc.stopped")
    };
    let lamp = if !exe || !cfg {
        "warn"
    } else if running {
        "ok"
    } else {
        "warn"
    };

    let mut values = serde_json::Map::new();
    let ver = {
        let v = s(kv_state(kv).get("version"));
        if v.is_empty() {
            TELDRIVE_VER.to_string()
        } else {
            v
        }
    };
    if exe {
        values.insert("port".into(), json!(port));
        values.insert("deployed_version".into(), json!(ver.clone()));
    }
    // 维护页：当前版本永远显示；latest_version 只在检查过之后有值，
    // 升级按钮也只在「上游确实更新 + 拿到了可信校验值」时才亮。
    values.insert("cur_version".into(), json!(ver.clone()));
    let upd = kv_state(kv).get("upd").cloned().unwrap_or(Value::Null);
    let latest = s(upd.get("latest"));
    let trusted = upd
        .get("trusted")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let checked_at = s(upd.get("checked_at"));
    values.insert("latest_version".into(), json!(latest));
    let can_update = exe && trusted && crate::update::ver_gt(&latest, &ver);
    let is_latest = !latest.is_empty() && !crate::update::ver_gt(&latest, &ver);
    // 「上次检查」没记下时间（旧宿主没传 now）时说清楚，别渲染成一对空括号。
    let checked_show = if checked_at.is_empty() {
        t("upd.checked_unknown")
    } else {
        checked_at.clone()
    };

    let mut checks = vec![
        json!({ "label": t("deploy.file.teldrive"), "value": exe_file, "ok": exe }),
        json!({ "label": "config.yaml", "value": cfg_file, "ok": cfg }),
        json!({ "label": f(&t("svc.running"), &[&port.to_string()]), "value": "", "ok": running }),
    ];
    if uses_portable_db(kv) {
        // 便携库是本插件的责任：和 teldrive 一样列出来，端口通不通一眼能看到。
        let pg_port = pg_port_of(kv);
        checks.push(json!({
            "label": f(&t("svc.pg_check"), &[&pg_port.to_string()]),
            "value": "",
            "ok": pg_open
        }));
    }
    if exe {
        // 版本放在公共 checks 区：不在「维护」页也要能一眼看到有没有新版。
        let (value, ok) = if can_update {
            (f(&t("upd.check_avail"), &[&ver, &latest]), false)
        } else if is_latest && !checked_at.is_empty() {
            (f(&t("upd.check_latest"), &[&ver]), true)
        } else {
            (ver.clone(), true)
        };
        checks.push(json!({ "label": t("upd.check_label"), "value": value, "ok": ok }));
    }

    // 登录相关的按钮在 store::panel 里也判一次，两处共用同一套规则。
    let logged = !s(kv_state(kv).get("api_key")).is_empty();
    let (flow, need_pw) = crate::store::flow_of(kv);

    // 维护页的说明文字：有可信新版时给出目标版本与上次检查时间，已是最新时也一样
    // 告诉用户这个结论是什么时候得出的。
    let mut hints = json!({ "hint_svc": t("hint.teldrive") });
    if can_update {
        hints["hint_upd"] = json!(f(&t("upd.hint.avail"), &[&latest, &ver, &checked_show]));
    } else if exe && is_latest && !checked_at.is_empty() {
        hints["hint_upd"] = json!(f(&t("upd.hint.latest"), &[&ver, &checked_at]));
    }

    let mut body = json!({
        "status": status,
        "lamp": lamp,
        "values": Value::Object(values),
        "checks": checks,
        "hints": hints,
        "enabled": {
            "deploy": true,
            "start": exe && cfg && !running,
            "stop": running,
            "open_dir": exe,
            // 登录相关按钮这里也要判：刷新状态是最常点的动作，宿主把「没提到的控件」
            // 当作可用，只写 deployment 那几个键的话，登录后刷新一下它们又亮了。
            "login_start": !logged,
            "qr_start": !logged,
            "qr_poll": !logged && !flow.is_empty() && !need_pw,
            "login_verify": !logged && !flow.is_empty() && !need_pw,
            "login_password": !logged && need_pw,
            "logout": logged,
            // 维护页：没装 teldrive 就没什么可查、可升级的；升级还要求上游确有新版
            // 且拿到了官方校验值——两个条件缺一个就把按钮压灰，而不是点了才报错。
            "check_update": exe,
            "update": can_update,
        }
    });
    // 频道下拉、机器人清单、登录后隐藏 ④ 段这些两个面板都要一致：
    // 刷新状态是用户最常点的动作，只在「④ Telegram 登录」面板里隐藏的话，
    // 点一下刷新整段又冒出来了。
    crate::store::decorate(kv, &mut body);
    body
}

pub fn on_state(id: u64, rq: &Rq) -> Value {
    match state_s(&rq.state, "step").as_str() {
        // 端口存在 kv 里，所以得先取 kv 才知道去探哪个端口。
        "" => need(
            id,
            json!({ "step": "meta" }),
            vec![need_item("kv.get_all", "kv", json!({}))],
        ),

        "meta" => {
            let kv = got(&rq.provided, "kv");
            if let Some(e) = got_err(&rq.provided, "kv") {
                return fail(id, &e);
            }
            let (p, port) = ctx(&kv);
            if p.root.is_empty() {
                return done(id, panel(&kv, port, false, false, false, false));
            }
            let mut list = vec![
                need_item("fs.meta", "exe", json!({ "path": p.teldrive_exe() })),
                need_item("fs.meta", "cfgmet", json!({ "path": p.cfg })),
                need_item(
                    "net.port_open",
                    "open",
                    json!({ "port": port, "timeout_ms": 800 }),
                ),
            ];
            let h = handle_of(&kv);
            if !h.is_empty() {
                list.push(need_item("proc.status", "proc", json!({ "handle": h })));
            }
            if uses_portable_db(&kv) {
                // 顺手看一眼数据库端口，面板上那条检查要用。
                list.push(need_item(
                    "net.port_open",
                    "pgopen",
                    json!({ "port": pg_port_of(&kv), "timeout_ms": 500 }),
                ));
            }
            // 打开时自动检测：只有开了开关、宿主给了时间、距上次检查够久时才多问这三个
            // 能力。其余情况一个网络请求都不发、一个字节都不写，刷新仍是只读的。
            let now = now_unix(&rq.now);
            let auto = crate::update::auto_check_due(&rq.form, &kv, now);
            let mut st = json!({ "step": "report", "kv": kv, "port": port });
            if auto {
                st["auto"] = json!({ "now": now });
                list.push(need_item("env.info", "env", json!({})));
                list.push(crate::update::probe_version_timeout(
                    &p,
                    crate::update::AUTO_VERSION_TIMEOUT_MS,
                ));
                list.push(need_item(
                    "http.text",
                    "api",
                    json!({ "url": crate::update::API, "timeout_ms": 4000 }),
                ));
            }
            need(id, st, list)
        }

        "report" => {
            let kv = rq.state.get("kv").cloned().unwrap_or(Value::Null);
            let port = state_port(&rq.state);
            let exe = got(&rq.provided, "exe")
                .get("exists")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let cfg = got(&rq.provided, "cfgmet")
                .get("exists")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let open = got(&rq.provided, "open")
                .get("open")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let proc_running = got(&rq.provided, "proc")
                .get("running")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let pg_open = got(&rq.provided, "pgopen")
                .get("open")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            // 端口通但没有句柄 = 进程是别人起的（例如手动跑的命令行）。
            let running = proc_running || (open && exe);
            // exe 没了就别写检查结果：那时候「版本」已经无从谈起，硬写一个
            // checked_unix 只会让用户 24 小时内看不到真实的部署状态。
            if exe && rq.state.get("auto").is_some() {
                return auto_report(id, rq, &kv, port, exe, cfg, running, pg_open);
            }
            let mut body = panel(&kv, port, exe, cfg, running, pg_open);
            // 关掉面板再打开时，扫码那张图还在磁盘上、路径还记在 kv 里，
            // 所以照样挂上去 —— 否则用户刚扫一半，切个页面回来码就没了。
            if qr_of(&kv) {
                body = with_qr(body, &ctx(&kv).0);
            }
            done(id, body)
        }

        // 自动检测发现有新版：这一轮才去取校验文件，核过 SHA256 才写 trusted。
        "auto_sums" => {
            let kv = rq.state.get("kv").cloned().unwrap_or(Value::Null);
            let port = state_port(&rq.state);
            let exe = state_bool(&rq.state, "exe");
            let cfg = state_bool(&rq.state, "cfg");
            let running = state_bool(&rq.state, "running");
            let pg_open = state_bool(&rq.state, "pg_open");
            let auto = rq.state.get("auto").cloned().unwrap_or(Value::Null);
            let now = auto.get("now").and_then(|v| v.as_u64()).unwrap_or(0);
            let checked = s(auto.get("checked"));
            let latest = s(auto.get("latest"));
            let ver = s(auto.get("ver"));
            let zip = s(auto.get("zip"));
            let html = s(auto.get("html"));
            let probed = auto
                .get("probed")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let sums = got(&rq.provided, "sums");
            let sums_err = got_err(&rq.provided, "sums");
            let sums_code = sums.get("status").and_then(|v| v.as_u64()).unwrap_or(0);
            let version = if probed { Some(ver.as_str()) } else { None };
            if sums_err.is_some() || sums_code != 200 {
                // 校验文件没取到是瞬时故障：只做 1 小时退避，别写 checked_unix ——
                // 否则一次超时就会把「有新版本」这个结论锁死 24 小时。
                let op = crate::update::failed_op(&kv, version, now);
                return auto_finish(id, &kv, &op, port, exe, cfg, running, pg_open);
            }
            let sum = crate::update::checksum_of(&s(sums.get("body")), &zip);
            let op = crate::update::checked_op(
                &kv,
                version,
                json!({
                    "latest": latest,
                    "trusted": sum.is_some(),
                    "sha256": sum.unwrap_or_default(),
                    "checked_at": checked,
                    "checked_unix": now,
                    "release_url": html,
                }),
            );
            auto_finish(id, &kv, &op, port, exe, cfg, running, pg_open)
        }

        _ => fail(id, &t("action.unknown")),
    }
}

fn state_port(st: &Value) -> u16 {
    st.get("port")
        .and_then(|v| v.as_u64())
        .unwrap_or(DEFAULT_PORT as u64) as u16
}

fn state_bool(st: &Value, key: &str) -> bool {
    st.get(key).and_then(|v| v.as_bool()).unwrap_or(false)
}

fn qr_of(kv: &Value) -> bool {
    !s(kv_state(kv).get("login").and_then(|l| l.get("qr_url"))).is_empty()
}

/// 打开面板时那次自动检查的结果。
///
/// 三条纪律：不弹错误 toast、不把面板灯染红、失败 1h 内不再问。上游有新版但没拿到
/// 校验值时照实记 `trusted: false`（升级按钮不会亮），而不是当成「已是最新」。
fn auto_report(
    id: u64,
    rq: &Rq,
    kv: &Value,
    port: u16,
    exe: bool,
    cfg: bool,
    running: bool,
    pg_open: bool,
) -> Value {
    let auto = rq.state.get("auto").cloned().unwrap_or(Value::Null);
    let now = auto.get("now").and_then(|v| v.as_u64()).unwrap_or(0);
    let checked = now_local(&rq.now);
    // 探测到的真实版本才回写：探不到就把 kv 里的号留着，别改坏。
    let probed = crate::update::version_probed(&rq.provided, "ver");
    let ver = crate::update::detected_version(&rq.provided, "ver", kv);
    let api = got(&rq.provided, "api");
    let code = api.get("status").and_then(|v| v.as_u64()).unwrap_or(0);
    let parsed: Value = if code == 200 && got_err(&rq.provided, "api").is_none() {
        serde_json::from_str(&s(api.get("body"))).unwrap_or(Value::Null)
    } else {
        Value::Null
    };
    let env = got(&rq.provided, "env");
    let arch = crate::update::arch_of(&env);
    let unix = ctx(kv).0.unix
        || s(env.get("os")).eq_ignore_ascii_case("linux")
        || crate::paths::is_unix_path(&s(env.get("data_dir")));
    let parsed_rel = crate::update::parse_release(&parsed, &arch, unix);
    let Ok(Some(rel)) = parsed_rel else {
        // 离线、超时、上游不是 release、没有本机架构的包：静默记退避，不惊动用户。
        let op = crate::update::failed_op(kv, if probed { Some(ver.as_str()) } else { None }, now);
        return auto_finish(id, kv, &op, port, exe, cfg, running, pg_open);
    };
    let version = if probed { Some(ver.as_str()) } else { None };
    if !crate::update::ver_gt(&rel.ver, &ver) {
        let op = crate::update::checked_op(
            kv,
            version,
            json!({
                "latest": rel.ver,
                "trusted": false,
                "sha256": "",
                "checked_at": checked,
                "checked_unix": now,
                "release_url": rel.html,
            }),
        );
        return auto_finish(id, kv, &op, port, exe, cfg, running, pg_open);
    }
    // 有新版：再要一轮官方校验文件，核过 SHA256 才算可信。
    need(
        id,
        json!({
            "step": "auto_sums",
            "kv": kv,
            "port": port,
            "exe": exe,
            "cfg": cfg,
            "running": running,
            "pg_open": pg_open,
            "auto": {
                "now": now,
                "checked": checked,
                "probed": probed,
                "ver": ver,
                "latest": rel.ver,
                "zip": rel.zip,
                "html": rel.html,
            },
        }),
        vec![need_item(
            "http.text",
            "sums",
            json!({ "url": rel.sums_url, "timeout_ms": 4000 }),
        )],
    )
}

/// 写回检查结果并重画面板。面板从「写完之后的 kv」渲染，版本行与升级按钮当轮就变。
fn auto_finish(
    id: u64,
    kv: &Value,
    op: &Value,
    port: u16,
    exe: bool,
    cfg: bool,
    running: bool,
    pg_open: bool,
) -> Value {
    let view = state_view(op);
    let mut body = panel(&view, port, exe, cfg, running, pg_open);
    if qr_of(kv) {
        body = with_qr(body, &ctx(kv).0);
    }
    done_ops(id, vec![op.clone()], body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Map;

    /// 只回答启停流程会问到的那几个能力，顺便记下每次 `proc.start` 的
    /// `keep_on_exit`，用来断言「随软件启停」真的传到了宿主。
    struct Fake {
        kv: Value,
        running: bool,
        pg_running: bool,
        start_fails: bool,
        /// 本机 `teldrive.exe version` 的输出（空串 = 探测失败）
        version_out: String,
        /// 上游 release 接口是否可用
        api_ok: bool,
        /// 官方校验文件内容
        sums: String,
        /// 取校验文件时返回的 HTTP 状态码（默认 200）
        sums_status: u64,
        /// `fs.meta` 说 teldrive.exe 在不在
        exe_exists: bool,
        /// `proc.stop` 是否真的停掉了那个进程。false = 句柄已经随 RCGUI 重启失效
        /// （宿主回 `{stopped:false}`），或者干脆回 `_error`（`stop_errors`）。
        stop_ok: bool,
        /// `proc.stop` 是回 `{stopped:false}` 还是直接报错。两种都必须能回退。
        stop_errors: bool,
        /// 兜底脚本能不能命中本插件路径的进程。false = 端口被外部程序占着。
        fallback_hits: bool,
        /// 进程已经退掉、端口却还没释放的探测次数（Windows 上 `taskkill` 之后
        /// 有几十毫秒的滞后）。用来覆盖「回退 + 1 次端口重试」的 6 轮最坏路径。
        port_lag: u64,
        /// 每次 `proc.run` 的脚本/参数，用来断言兜底真的发了、且只认本插件路径。
        runs: Vec<String>,
        keep: Vec<bool>,
        calls: Vec<String>,
        /// 走完一个动作一共用了几轮（宿主对面板动作的预算就是 16 轮）。
        rounds: u64,
    }

    impl Fake {
        fn new() -> Fake {
            Fake {
                kv: json!({
                    "root": "C:\\data\\plugins\\teldrive",
                    "port": 8080,
                    "mode": "portable",
                    "pgport": 5433,
                }),
                running: false,
                pg_running: false,
                start_fails: false,
                version_out: String::new(),
                api_ok: true,
                sums: format!("{}  teldrive-9.9.9-windows-amd64.zip\n", "1".repeat(64)),
                sums_status: 200,
                exe_exists: true,
                stop_ok: true,
                stop_errors: false,
                fallback_hits: true,
                port_lag: 0,
                runs: Vec::new(),
                keep: Vec::new(),
                calls: Vec::new(),
                rounds: 0,
            }
        }

        /// 收尾那一轮写的 `_state`（把 ops 应用一遍），用来断言句柄真的被清掉了。
        fn kv_state_after(&self, out: &Value) -> Value {
            let kv = json!({ "_state": self.kv.clone() });
            let mut st = kv_state(&kv);
            let ops = out
                .get("ops")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            for op in ops {
                let is_state = op.get("op").and_then(|v| v.as_str()) == Some("kv.set")
                    && op.get("key").and_then(|v| v.as_str()) == Some("_state");
                if is_state {
                    st = op
                        .get("value")
                        .and_then(|v| v.as_object())
                        .cloned()
                        .unwrap_or_default();
                }
            }
            Value::Object(st)
        }

        fn answer(&mut self, cap: &str, p: &Value) -> Value {
            match cap {
                "kv.get_all" => json!({ "_state": self.kv }),
                "fs.meta" => {
                    let path = s(p.get("path"));
                    json!({
                        "exists": if path.ends_with("teldrive.exe") {
                            self.exe_exists
                        } else {
                            true
                        }
                    })
                }
                "net.port_open" => {
                    let port = p.get("port").and_then(|v| v.as_u64()).unwrap_or(0);
                    if port == 5433 {
                        json!({ "open": self.pg_running })
                    } else {
                        // 进程已经不在、端口还没释放时，头几次探测仍报「开着」。
                        if !self.running && self.port_lag > 0 {
                            self.port_lag -= 1;
                            return json!({ "open": true });
                        }
                        json!({ "open": self.running })
                    }
                }
                "proc.start" => {
                    let program = s(p.get("program"));
                    self.keep.push(
                        p.get("keep_on_exit")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(true),
                    );
                    if program.ends_with("postgres.exe") {
                        self.pg_running = true;
                        json!({ "handle": "pg#1", "pid": 11 })
                    } else if self.start_fails {
                        json!({ "_error": "进程启动后立刻退出" })
                    } else {
                        self.running = true;
                        json!({ "handle": "td#1", "pid": 12 })
                    }
                }
                "proc.status" => json!({ "running": self.running, "pid": 12 }),
                "proc.stop" => {
                    if self.stop_errors {
                        return json!({ "_error": "找不到该进程的句柄" });
                    }
                    if !self.stop_ok {
                        // 句柄失效：进程还在跑，宿主已经管不到它了。
                        return json!({ "stopped": false });
                    }
                    // 按句柄区分停的是谁：teldrive 的句柄只关服务端口，便携库的
                    // 句柄只关库端口。一刀切同时关两个会掩盖单侧漏停的缺陷。
                    if s(p.get("handle")).starts_with("pg") {
                        self.pg_running = false;
                    } else {
                        self.running = false;
                    }
                    json!({ "stopped": true })
                }
                "env.info" => json!({ "arch": "x86_64", "data_dir": "C:\\data" }),
                "proc.run" => {
                    let text = format!("{p}");
                    self.runs.push(text.clone());
                    // 兜底脚本：脚本里带了哪一段就只关哪一侧，命中才真的关掉。
                    // 也顺便记下脚本是否真的包含 TD= / PG=，用例据此断言范围。
                    let is_td = text.contains("TD=");
                    let is_pg = text.contains("PG=");
                    if text.contains("ExecutablePath") && text.contains("taskkill") {
                        let mut out = String::new();
                        if is_td {
                            if self.fallback_hits {
                                self.running = false;
                                out.push_str("TD=KILLED 6260\n");
                            } else {
                                out.push_str("TD=SKIP\n");
                            }
                        }
                        if is_pg {
                            if self.fallback_hits {
                                self.pg_running = false;
                                out.push_str("PG=KILLED 5764\n");
                            } else {
                                out.push_str("PG=SKIP\n");
                            }
                        }
                        return json!({ "code": 0, "stdout": out, "stderr": "" });
                    }
                    json!({ "code": 0, "stdout": self.version_out, "stderr": "" })
                }
                "http.text" => {
                    let url = s(p.get("url"));
                    if url.ends_with(crate::update::SUMS_ASSET) {
                        if self.sums_status != 200 {
                            json!({ "status": self.sums_status, "body": "" })
                        } else {
                            json!({ "status": 200, "body": self.sums })
                        }
                    } else if url.contains("api.github.com") {
                        if self.api_ok {
                            json!({ "status": 200, "body": json!({
                                "tag_name": "v9.9.9",
                                "assets": [
                                    { "name": "teldrive-9.9.9-windows-amd64.zip" },
                                    { "name": "teldrive_checksums.txt" },
                                ],
                            }).to_string() })
                        } else {
                            json!({ "status": 502, "body": "" })
                        }
                    } else {
                        json!({ "status": 200, "body": "ok" })
                    }
                }
                other => panic!("unexpected capability in test: {other}"),
            }
        }
    }

    /// 走真实的 dispatch，把 need 一个个喂回去，返回收尾那一轮的回包。
    fn drive(f: &mut Fake, action: &str, form: Value) -> Value {
        drive_at(f, action, form, Value::Null)
    }

    /// 同上，但带上宿主会给的 `now`（自动检测更新的门槛之一）。
    fn drive_at(f: &mut Fake, action: &str, form: Value, now: Value) -> Value {
        let mut provided = Map::new();
        let mut state = Value::Null;
        for round in 1..=16u64 {
            f.rounds = round;
            let params = json!({
                "action": action,
                "form": form,
                "provided": Value::Object(provided),
                "state": state,
                "lang": "zh",
                "now": now,
            });
            let out = crate::dispatch(1, &params);
            if let Some(list) = out.get("need").and_then(|v| v.as_array()).cloned() {
                provided = Map::new();
                for item in list {
                    let cap = s(item.get("cap"));
                    let key = s(item.get("key"));
                    let p = item.get("params").cloned().unwrap_or(Value::Null);
                    f.calls.push(cap.clone());
                    let v = f.answer(&cap, &p);
                    provided.insert(key, v);
                }
                state = out.get("state").cloned().unwrap_or(Value::Null);
                continue;
            }
            return out;
        }
        panic!("状态机 16 轮内没有结束");
    }

    fn body_of(out: &Value) -> Value {
        out.get("result")
            .and_then(|r| r.get("body"))
            .cloned()
            .unwrap_or(Value::Null)
    }

    #[test]
    fn autostart_does_nothing_when_the_toggle_is_off() {
        let mut f = Fake::new();
        let out = drive(&mut f, "autostart", json!({ "follow_app": "false" }));
        assert!(f.calls.is_empty(), "不该问任何能力: {:?}", f.calls);
        assert_eq!(body_of(&out), json!({}));
    }

    #[test]
    fn autostart_stays_quiet_when_the_plugin_is_not_deployed() {
        let mut f = Fake::new();
        f.kv = json!({ "root": "", "port": 8080 });
        let out = drive(&mut f, "autostart", json!({ "follow_app": "true" }));
        assert_eq!(f.calls, vec!["kv.get_all"], "只取 kv 就该收手");
        assert_eq!(body_of(&out), json!({}));
        assert!(f.keep.is_empty(), "没部署不该起任何进程");
    }

    #[test]
    fn autostart_never_starts_a_second_instance_on_an_open_port() {
        let mut f = Fake::new();
        f.running = true;
        drive(&mut f, "autostart", json!({ "follow_app": "true" }));
        assert!(
            !f.calls.iter().any(|c| c == "proc.start"),
            "端口已开就不能再起一个: {:?}",
            f.calls
        );
    }

    #[test]
    fn autostart_brings_the_portable_database_up_first_and_leaves_no_survivor() {
        let mut f = Fake::new();
        let out = drive(&mut f, "autostart", json!({ "follow_app": "true" }));
        assert_eq!(
            f.keep,
            vec![false, false],
            "便携库与 teldrive 都要跟着 RCGUI 退出: {:?}",
            f.calls
        );
        let out_text = format!("{out:?}");
        assert!(out_text.contains("td#1"), "句柄要写回 kv: {out_text}");
        assert!(out_text.contains("pg#1"), "库句柄也要记下: {out_text}");
        assert!(
            f.calls.iter().any(|c| c == "net.port_open"),
            "起库之后要先等端口就绪: {:?}",
            f.calls
        );
    }

    #[test]
    fn autostart_keeps_the_handle_when_teldrive_fails_to_start() {
        let mut f = Fake::new();
        f.kv = json!({
            "root": "C:\\data\\plugins\\teldrive",
            "port": 8080,
            "mode": "portable",
            "pgport": 5433,
            "pgproc": { "handle": "pg#1", "pid": 11 },
        });
        f.pg_running = true;
        f.start_fails = true;
        let out = drive(&mut f, "autostart", json!({ "follow_app": "true" }));
        // pg 已经在跑，只剩 teldrive 起不来：安静收场，但库的句柄要记进 kv。
        assert!(
            f.keep.iter().all(|k| !k),
            "开关开启后由宿主清理子进程: {:?}",
            f.keep
        );
        assert!(
            format!("{out:?}").contains("pg#1"),
            "库句柄要留着，「停止」才停得掉: {out:?}"
        );
        assert!(body_of(&out).get("toast").is_none(), "自启动失败不该弹提示");
    }

    #[test]
    fn manual_start_follows_the_toggle_too() {
        let mut off = Fake::new();
        drive(&mut off, "start", json!({ "follow_app": "false" }));
        assert_eq!(
            off.keep,
            vec![true, true],
            "关着开关时 teldrive 要活过 RCGUI: {:?}",
            off.calls
        );

        let mut on = Fake::new();
        drive(&mut on, "start", json!({ "follow_app": "true" }));
        assert_eq!(
            on.keep,
            vec![false, false],
            "开着开关时 teldrive 随 RCGUI 退出: {:?}",
            on.calls
        );
    }

    // ---------------- 0.4.3：打开面板时自动检测更新 ----------------

    const T: u64 = 1_700_000_000;

    fn auto_form(on: &str) -> Value {
        json!({ "follow_app": "true", "auto_check_update": on })
    }

    fn now_at(unix: u64) -> Value {
        json!({ "unix": unix, "local": "2023-11-14T22:13:20" })
    }

    #[test]
    fn a_refresh_with_now_checks_upstream_and_shows_the_new_version() {
        let mut f = Fake::new();
        f.version_out = "teldrive 2.0.14\n- commit: abc\n".to_string();
        let out = drive_at(&mut f, "state", auto_form("true"), now_at(T));
        assert!(f.calls.iter().any(|c| c == "http.text"), "{:?}", f.calls);
        let ops = format!("{:?}", out.get("ops"));
        // 真实版本与新版都写回 kv，同时记下检查时间。
        assert!(ops.contains("2.0.14"), "real version not written: {ops}");
        assert!(ops.contains("9.9.9"), "latest not recorded: {ops}");
        assert!(
            ops.contains("checked_unix"),
            "check time not recorded: {ops}"
        );
        // 公共 checks 区多一条「teldrive 版本」，有新版时是黄灯。
        let body = body_of(&out);
        let checks = body
            .get("checks")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        let vcheck = checks
            .into_iter()
            .find(|c| s(c.get("label")).contains("版本"))
            .expect("version check missing");
        assert_eq!(vcheck.get("ok").and_then(|v| v.as_bool()), Some(false));
        assert!(s(vcheck.get("value")).contains("9.9.9"), "{vcheck}");
        // 升级按钮这时可以点了（拿到了可信校验值）。
        assert_eq!(
            body.get("enabled")
                .and_then(|v| v.get("update"))
                .and_then(|v| v.as_bool()),
            Some(true)
        );
        assert!(body.get("toast").is_none(), "自动检测不该弹提示");
    }

    #[test]
    fn a_refresh_within_a_day_makes_no_request() {
        let mut f = Fake::new();
        f.kv["version"] = json!("2.0.14");
        f.kv["upd"] = json!({
            "latest": "2.0.14",
            "trusted": false,
            "checked_at": "2023-11-14T22:13:20",
            "checked_unix": T,
        });
        let out = drive_at(&mut f, "state", auto_form("true"), now_at(T + 3600));
        assert!(!f.calls.iter().any(|c| c == "http.text"), "{:?}", f.calls);
        assert!(!f.calls.iter().any(|c| c == "proc.run"), "{:?}", f.calls);
        assert!(out["ops"].as_array().map(|a| a.is_empty()).unwrap_or(false));
    }

    #[test]
    fn a_failed_auto_check_backs_off_for_an_hour() {
        let mut f = Fake::new();
        f.kv["upd"] = json!({ "err_unix": T - 60 });
        let out = drive_at(&mut f, "state", auto_form("true"), now_at(T));
        assert!(!f.calls.iter().any(|c| c == "http.text"), "{:?}", f.calls);
        assert!(out["ops"].as_array().map(|a| a.is_empty()).unwrap_or(false));
    }

    #[test]
    fn a_failed_auto_check_stays_quiet_and_records_the_backoff() {
        let mut f = Fake::new();
        f.api_ok = false;
        f.version_out = "teldrive 2.0.14".to_string();
        let out = drive_at(&mut f, "state", auto_form("true"), now_at(T));
        let body = body_of(&out);
        assert_ne!(
            body.get("lamp").and_then(|v| v.as_str()),
            Some("err"),
            "自动检测失败不能把面板染红"
        );
        assert!(body.get("toast").is_none(), "自动检测失败不该弹提示");
        let ops = format!("{:?}", out.get("ops"));
        assert!(ops.contains("err_unix"), "failure not recorded: {ops}");
    }

    #[test]
    fn the_auto_check_switch_off_makes_no_request() {
        let mut f = Fake::new();
        let out = drive_at(&mut f, "state", auto_form("false"), now_at(T));
        assert!(!f.calls.iter().any(|c| c == "http.text"), "{:?}", f.calls);
        assert!(out["ops"].as_array().map(|a| a.is_empty()).unwrap_or(false));
    }

    #[test]
    fn a_refresh_without_the_exe_does_not_write_a_check_result() {
        let mut f = Fake::new();
        f.exe_exists = false;
        let out = drive_at(&mut f, "state", auto_form("true"), now_at(T));
        // 只剩 meta 那轮问上游的那一次；没有 exe 就不该再取校验文件。
        assert_eq!(
            f.calls.iter().filter(|c| *c == "http.text").count(),
            1,
            "{:?}",
            f.calls
        );
        assert!(
            out["ops"].as_array().map(|a| a.is_empty()).unwrap_or(false),
            "nothing may be written without an exe: {:?}",
            out.get("ops")
        );
    }

    #[test]
    fn an_auto_check_that_cannot_fetch_the_checksum_backs_off_for_an_hour() {
        let mut f = Fake::new();
        f.version_out = "teldrive 2.0.14".to_string();
        f.sums_status = 503;
        let out = drive_at(&mut f, "state", auto_form("true"), now_at(T));
        let ops = format!("{:?}", out.get("ops"));
        // 一次 503 只是瞬时故障：记 err_unix 退避 1 小时，别写 checked_unix 锁一天。
        assert!(ops.contains("err_unix"), "backoff not recorded: {ops}");
        assert!(
            !ops.contains("checked_unix"),
            "a timeout must not lock the day: {ops}"
        );
    }

    #[test]
    fn a_refresh_without_now_stays_read_only() {
        let mut f = Fake::new();
        let out = drive(&mut f, "state", auto_form("true"));
        assert!(!f.calls.iter().any(|c| c == "http.text"), "{:?}", f.calls);
        assert!(out["ops"].as_array().map(|a| a.is_empty()).unwrap_or(false));
    }

    // ---------------- 0.4.3：「停止」必须真的停掉服务 ----------------

    /// 一个「已经在跑」的实例：端口开着，kv 里记着句柄与 pid。
    fn running_fake() -> Fake {
        let mut f = Fake::new();
        f.running = true;
        f.pg_running = true;
        f.kv["proc"] = json!({ "handle": "td#1", "pid": 6260 });
        f.kv["pgproc"] = json!({ "handle": "pg#1", "pid": 5764 });
        f
    }

    /// 兜底脚本必须只认本插件那两个 exe，绝不按名字或别的路径动手。
    fn assert_script_locks_our_paths(f: &Fake) {
        let script = f
            .runs
            .iter()
            .find(|r| r.contains("taskkill"))
            .expect("兜底脚本没有发出去");
        // 路径在 JSON 里是转义过的（`\` 变 `\\`），所以这里只断言关键片段。
        assert!(
            script.contains("teldrive\\\\bin\\\\teldrive.exe"),
            "脚本没锁定本插件的 teldrive.exe: {script}"
        );
        assert!(
            script.contains("pgsql\\\\bin\\\\postgres.exe"),
            "脚本没锁定本插件的 postgres.exe: {script}"
        );
        assert!(
            script.contains("-ieq $td") && script.contains("-ieq $pg"),
            "路径必须用 -ieq 精确比对: {script}"
        );
    }

    /// 最后一条兜底脚本（同一动作可能发不止一条）。
    fn last_script(f: &Fake) -> String {
        f.runs
            .iter()
            .rev()
            .find(|r| r.contains("taskkill"))
            .cloned()
            .expect("兜底脚本没有发出去")
    }

    #[test]
    fn a_live_handle_stops_the_service_without_the_powershell_fallback() {
        let mut f = running_fake();
        let out = drive(&mut f, "stop", json!({}));
        let body = body_of(&out);
        assert_eq!(body.get("lamp").and_then(|v| v.as_str()), Some("ok"));
        assert!(
            f.runs.is_empty(),
            "句柄有效时不该再跑兜底脚本: {:?}",
            f.runs
        );
        // 端口确实关了才允许写「已停止」，并把两个句柄都清掉。
        assert!(
            f.calls.iter().any(|c| c == "net.port_open"),
            "{:?}",
            f.calls
        );
        assert_eq!(f.kv_state_after(&out)["proc"], Value::Null);
        assert_eq!(f.kv_state_after(&out)["pgproc"], Value::Null);
        assert_eq!(
            body.get("enabled")
                .and_then(|v| v.get("stop"))
                .and_then(|v| v.as_bool()),
            Some(false),
            "停掉之后「停止」按钮该灰掉"
        );
    }

    #[test]
    fn a_stale_handle_falls_back_to_the_verified_path_stop() {
        // RCGUI 重启后旧句柄查不到：宿主回 {stopped:false}，进程其实还在。
        let mut f = running_fake();
        f.stop_ok = false;
        let out = drive(&mut f, "stop", json!({}));
        let body = body_of(&out);
        assert_script_locks_our_paths(&f);
        assert_eq!(body.get("lamp").and_then(|v| v.as_str()), Some("ok"));
        assert_eq!(f.kv_state_after(&out)["proc"], Value::Null);
        assert!(!f.running, "兜底脚本跑完端口该关了");
    }

    #[test]
    fn a_portable_database_without_a_handle_is_still_stopped() {
        // 场景 A：便携库没有句柄（proxy_apply / update 重启时复用了已在跑的库），
        // teldrive 句柄有效。旧逻辑在这里会因为 pgh 为空把 pg_ok 判成 true，
        // 直接报「已停止」而把 postgres.exe 漏在后台。
        let mut f = running_fake();
        f.kv["pgproc"] = Value::Null;
        let out = drive(&mut f, "stop", json!({}));
        let body = body_of(&out);
        let script = last_script(&f);
        assert!(
            !script.contains("TD="),
            "teldrive 已经用句柄停掉了，兜底脚本不该再停它: {script}"
        );
        assert!(
            script.contains("PG="),
            "便携库没有句柄，必须走兜底脚本停它: {script}"
        );
        assert!(!f.pg_running, "便携库必须真的被停掉");
        assert!(!f.running);
        assert_eq!(body.get("lamp").and_then(|v| v.as_str()), Some("ok"));
        assert_eq!(f.kv_state_after(&out)["pgproc"], Value::Null);
        // 顺序：先交给宿主停 teldrive，再发兜底脚本停库。
        let first_stop = f.calls.iter().position(|c| c == "proc.stop");
        let first_run = f.calls.iter().position(|c| c == "proc.run");
        assert!(first_stop < first_run, "顺序不对: {:?}", f.calls);
    }

    #[test]
    fn a_portable_database_handle_without_teldrive_never_leaves_the_port_open() {
        // 场景 B：proc 是 null、pgproc 非空（启动失败后留下的库句柄）。旧逻辑
        // 会先单独停库、再看 8080 仍开着，于是原样复现「找不到句柄」的报错。
        let mut f = running_fake();
        f.kv["proc"] = Value::Null;
        let out = drive(&mut f, "stop", json!({}));
        let body = body_of(&out);
        let script = last_script(&f);
        assert!(
            script.contains("TD=") && script.contains("PG="),
            "没有 teldrive 句柄时必须一条脚本里先停它再停库: {script}"
        );
        assert!(
            !f.calls.iter().any(|c| c == "proc.stop"),
            "没有 teldrive 句柄就不该先单独去停库: {:?}",
            f.calls
        );
        assert!(!f.running && !f.pg_running, "两个都得停掉");
        assert_eq!(body.get("lamp").and_then(|v| v.as_str()), Some("ok"));
        let st = f.kv_state_after(&out);
        assert_eq!(st["proc"], Value::Null);
        assert_eq!(st["pgproc"], Value::Null);
    }

    #[test]
    fn an_external_database_is_never_touched_by_the_fallback() {
        // 用外部数据库时既不该停库，也不该在脚本里带 PG 那一段。
        let mut f = running_fake();
        f.kv["mode"] = json!("existing");
        f.kv["pgproc"] = json!({ "handle": "pg#1", "pid": 5764 });
        let out = drive(&mut f, "stop", json!({}));
        assert!(
            f.runs.is_empty(),
            "两个句柄都有效时不该跑兜底脚本: {:?}",
            f.runs
        );
        assert_eq!(
            body_of(&out).get("lamp").and_then(|v| v.as_str()),
            Some("ok")
        );

        // 句柄失效时才回退，且只停 teldrive。
        let mut g = running_fake();
        g.kv["mode"] = json!("existing");
        g.stop_ok = false;
        drive(&mut g, "stop", json!({}));
        let script = last_script(&g);
        assert!(script.contains("TD="), "{script}");
        assert!(!script.contains("PG="), "外部数据库不归插件管: {script}");
    }

    #[test]
    fn a_handle_that_errors_falls_back_too() {
        // 有的宿主在句柄失效时直接给 _error，而不是 {stopped:false}。
        let mut f = running_fake();
        f.stop_errors = true;
        let out = drive(&mut f, "stop", json!({}));
        assert_script_locks_our_paths(&f);
        assert_eq!(
            body_of(&out).get("lamp").and_then(|v| v.as_str()),
            Some("ok")
        );
    }

    #[test]
    fn a_null_proc_still_stops_our_own_instance() {
        // 本机现场：kv 里 proc / pgproc 都是 null，进程却是本插件起的。
        let mut f = Fake::new();
        f.running = true;
        f.pg_running = true;
        f.kv["proc"] = Value::Null;
        f.kv["pgproc"] = Value::Null;
        let out = drive(&mut f, "stop", json!({}));
        let body = body_of(&out);
        assert_script_locks_our_paths(&f);
        assert_eq!(body.get("lamp").and_then(|v| v.as_str()), Some("ok"));
        assert_eq!(
            body.get("status").and_then(|v| v.as_str()),
            Some(t("svc.stopped_toast").as_str())
        );
        assert!(
            !f.calls.iter().any(|c| c == "proc.stop"),
            "没有句柄就不该拿空句柄去问宿主: {:?}",
            f.calls
        );
    }

    #[test]
    fn an_external_process_on_the_port_is_never_reported_as_stopped() {
        // 端口被无关程序占着：兜底脚本 SKIP，复探之后端口仍通。
        let mut f = running_fake();
        f.stop_ok = false;
        f.fallback_hits = false;
        let out = drive(&mut f, "stop", json!({}));
        let body = body_of(&out);
        assert_eq!(body.get("lamp").and_then(|v| v.as_str()), Some("err"));
        assert!(
            !body["status"].as_str().unwrap_or("").is_empty(),
            "必须给出原因"
        );
        assert!(body.get("toast").is_some(), "必须提示用户手动处理: {body}");
        // 至少重试过一次端口，而且失败态下「停止」还能再点。
        assert!(
            f.calls.iter().filter(|c| *c == "net.port_open").count() >= 2,
            "端口必须复核: {:?}",
            f.calls
        );
        assert_eq!(
            body.get("enabled")
                .and_then(|v| v.get("stop"))
                .and_then(|v| v.as_bool()),
            Some(true)
        );
    }

    #[test]
    fn stopping_an_already_stopped_service_is_idempotent() {
        // 端口本来就关着：不管有没有句柄，点「停止」都该安静收场。
        let mut f = Fake::new();
        f.kv["proc"] = json!({ "handle": "td#1", "pid": 6260 });
        let out = drive(&mut f, "stop", json!({}));
        let body = body_of(&out);
        assert_eq!(body.get("lamp").and_then(|v| v.as_str()), Some("ok"));
        assert_eq!(f.kv_state_after(&out)["proc"], Value::Null);

        let mut g = Fake::new();
        g.kv["proc"] = Value::Null;
        let out = drive(&mut g, "stop", json!({}));
        assert_eq!(
            body_of(&out).get("lamp").and_then(|v| v.as_str()),
            Some("ok")
        );
    }

    #[test]
    fn stop_without_a_deployed_root_asks_for_a_path() {
        let mut f = Fake::new();
        f.kv = json!({ "root": "", "port": 8080 });
        let out = drive(&mut f, "stop", json!({}));
        assert_eq!(f.calls, vec!["kv.get_all"], "没路径就什么都不该动");
        assert!(f.runs.is_empty());
        assert_eq!(
            body_of(&out).get("lamp").and_then(|v| v.as_str()),
            Some("err")
        );
    }

    #[test]
    fn the_stop_state_machine_stays_inside_six_rounds() {
        // 最坏路径：旧句柄失效 + 回退兜底脚本 + 端口滞后触发 1 次重试 = 6 轮。
        // 让端口在进程退掉后再多报两次「开着」，才会真的走进 tries 0 -> 1 那一轮。
        let mut f = running_fake();
        f.stop_ok = false;
        f.port_lag = 1;
        let out = drive(&mut f, "stop", json!({}));
        assert!(out.get("state").is_none(), "收尾那一轮不该再要能力: {out}");
        assert_eq!(f.rounds, 6, "最坏路径应当正好 6 轮");
        assert!(f.rounds <= 6, "停止最多 6 轮，实际 {}", f.rounds);
        // 重试之后端口确实关了，结论仍然是成功。
        assert_eq!(
            body_of(&out).get("lamp").and_then(|v| v.as_str()),
            Some("ok")
        );
        assert!(
            f.calls.iter().filter(|c| *c == "net.port_open").count() >= 3,
            "必须真的重试过端口: {:?}",
            f.calls
        );
    }

    #[test]
    fn the_worst_case_still_refuses_to_claim_success() {
        // 同样 6 轮的最坏路径，但端口始终被外部程序占着：结论必须是失败。
        let mut f = running_fake();
        f.stop_ok = false;
        f.fallback_hits = false;
        f.port_lag = 0;
        let out = drive(&mut f, "stop", json!({}));
        let body = body_of(&out);
        assert!(f.rounds <= 6, "停止最多 6 轮，实际 {}", f.rounds);
        assert_eq!(body.get("lamp").and_then(|v| v.as_str()), Some("err"));
    }

    #[test]
    fn linux_stop_fallback_verifies_proc_exe_via_sh() {
        let p = Paths::new("/home/alice/.config/rcgui/plugins/teldrive");
        let kv = json!({
            "_state": {
                "root": p.root,
                "proc": { "pid": 4321 },
                "pgproc": { "pid": 4322 },
            }
        });
        let item = stop_all_fallback_need(&kv, &p, true, true);
        let params = item.get("params").unwrap();
        assert_eq!(s(params.get("program")), "sh");
        let script = s(params.get("args").and_then(|a| a.get(1)));
        assert!(script.contains("/proc/$TPID/exe"), "{script}");
        assert!(script.contains("/bin/teldrive'"), "{script}");
        assert!(script.contains("/pg/pgsql/bin/postgres'"), "{script}");
        assert!(script.contains("/pg/pgsql/bin/pg_ctl'"), "{script}");

        let kill = kill_need("stop_pid", 4321, &p.teldrive_exe(), &p.log_file);
        assert_eq!(s(kill["params"].get("program")), "sh");
        let kscript = s(kill["params"]["args"].get(1));
        assert!(kscript.contains("/proc/4321/exe"), "{kscript}");
        assert!(kscript.contains("KILLED") && kscript.contains("SKIP"));
    }
}

pub fn on_start(id: u64, rq: &Rq) -> Value {
    start_impl(id, rq, false)
}

/// 启动事件只处理已经部署的实例。面板刷新不走这条路径。
pub fn on_autostart(id: u64, rq: &Rq) -> Value {
    if !follow_app(&rq.form) {
        return done(id, json!({}));
    }
    start_impl(id, rq, true)
}

fn start_impl(id: u64, rq: &Rq, auto: bool) -> Value {
    // 开关每轮都由宿主带进来，所以每轮重算；这样用户在面板上改完再点启动就生效。
    let keep = !follow_app(&rq.form);
    match state_s(&rq.state, "step").as_str() {
        "" => need(
            id,
            json!({ "step": "go" }),
            vec![need_item("kv.get_all", "kv", json!({}))],
        ),

        "go" => {
            let kv = got(&rq.provided, "kv");
            let (p, port) = ctx(&kv);
            if p.root.is_empty() {
                if auto {
                    return done(id, json!({}));
                }
                return fail(id, &t("deploy.need_path"));
            }
            need(
                id,
                json!({ "step": "meta", "kv": kv }),
                vec![
                    need_item("fs.meta", "exe", json!({ "path": p.teldrive_exe() })),
                    need_item("fs.meta", "cfgmet", json!({"path":p.cfg})),
                    // 探端口就知道服务还在不在：RCGUI 重启后宿主进程表是空的，
                    // kv 里留下的句柄查不出真实状态，而进程本身可能还活着。
                    need_item(
                        "net.port_open",
                        "topen",
                        json!({ "port": port, "timeout_ms": 500 }),
                    ),
                ],
            )
        }

        "meta" => {
            let kv = rq.state.get("kv").cloned().unwrap_or(Value::Null);
            let (p, port) = ctx(&kv);
            if !file_ready(&rq.provided, "exe") || !file_ready(&rq.provided, "cfgmet") {
                if auto {
                    return done(id, json!({}));
                }
                return fail(id, &t("svc.not_deployed"));
            }
            // 端口通着就是已经在跑了 —— 可能是上一次 RCGUI 会话留下的（keep_on_exit
            // 让进程活到了现在），那种情况下 kv 里的句柄早就失效，只有端口说实话。
            if open_of(&rq.provided, "topen") {
                if auto {
                    return done(id, json!({}));
                }
                return done(
                    id,
                    json!({
                        "status": f(&t("svc.running"), &[&port.to_string()]),
                        "lamp": "ok",
                        "enabled": { "start": false, "stop": true },
                    }),
                );
            }
            // 便携库平时也由我们起：teldrive 连不上它就没法启动。
            // 这里每次都探端口，不信 kv 里的 pgproc 句柄：上一个 RCGUI 会话留下的
            // 句柄早就不在进程表里了，信它就会直接起 teldrive 然后连库失败。
            if uses_portable_db(&kv) {
                return need(
                    id,
                    json!({ "step": "pgprobe", "kv": kv, "port": port }),
                    vec![need_item(
                        "net.port_open",
                        "pgopen",
                        json!({ "port": pg_port_of(&kv), "timeout_ms": 800 }),
                    )],
                );
            }
            start_need(id, &kv, &p, port, &Value::Null, keep)
        }

        // 库端口不通才去拉 postgres；通了说明已经有实例，别起第二个。
        "pgprobe" => {
            let kv = rq.state.get("kv").cloned().unwrap_or(Value::Null);
            let (p, port) = ctx(&kv);
            if got(&rq.provided, "pgopen")
                .get("open")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
            {
                // 端口已经通了：库里可能还留着我们自己起的那个实例的句柄，带上它，
                // 免得 report 又把句柄写成空、之后「停止」停不掉库。
                let pgproc = kv_state(&kv).get("pgproc").cloned().unwrap_or(Value::Null);
                return start_need(id, &kv, &p, port, &pgproc, keep);
            }
            need(
                id,
                json!({ "step": "pgup", "kv": kv, "port": port }),
                vec![pg_start_need("pgproc", &p, pg_port_of(&kv), keep)],
            )
        }

        // postgres 刚起，宿主已经确认它没立刻退出；把句柄带上继续起 teldrive。
        "pgup" => {
            let kv = rq.state.get("kv").cloned().unwrap_or(Value::Null);
            let (_, port) = ctx(&kv);
            if let Some(e) = got_err(&rq.provided, "pgproc") {
                return fail(id, &f(&t("svc.pg_start_fail"), &[&e]));
            }
            let pgproc = got(&rq.provided, "pgproc");
            if s(pgproc.get("handle")).is_empty() {
                return fail(id, &t("svc.not_deployed"));
            }
            need(
                id,
                json!({"step":"pgready","kv":kv,"port":port,"pgproc":pgproc,"tries":0}),
                vec![need_item(
                    "net.port_open",
                    "pgopen",
                    json!({"port":pg_port_of(&kv),"timeout_ms":1500}),
                )],
            )
        }
        // timeout_ms 只约束单次连接。服务拒绝连接时会立即返回，必须隔一段时间再探测。
        "pgready" => {
            let kv = kv_pick(rq);
            let (p, port) = ctx(&kv);
            let pgproc = rq.state.get("pgproc").cloned().unwrap_or(Value::Null);
            if open_of(&rq.provided, "pgopen") {
                return start_need(id, &kv, &p, port, &pgproc, keep);
            }
            let tries = rq.state["tries"].as_u64().unwrap_or(0);
            if tries >= 3 {
                let mut resp = fail(
                    id,
                    &f(
                        &t("deploy.pg_not_ready"),
                        &[&pg_port_of(&kv).to_string(), &p.pg_log()],
                    ),
                );
                resp["ops"] = json!([state_op(&kv, |st| {
                    st.insert("pgproc".into(), pgproc);
                })]);
                return resp;
            }
            let mut st = rq.state.clone();
            st["tries"] = json!(tries + 1);
            need(
                id,
                st,
                vec![
                    delay_need("delay", &p, 2),
                    need_item(
                        "net.port_open",
                        "pgopen",
                        json!({"port":pg_port_of(&kv),"timeout_ms":1500}),
                    ),
                ],
            )
        }

        // 进程刚起，给它一秒，然后同时问「还活着吗」和「健康检查通吗」。
        "up" => {
            let kv = rq.state.get("kv").cloned().unwrap_or(Value::Null);
            let port = rq
                .state
                .get("port")
                .and_then(|v| v.as_u64())
                .unwrap_or(DEFAULT_PORT as u64) as u16;
            let start_error = |msg: String| {
                let mut response = fail(id, &msg);
                if auto {
                    response["result"]["body"]
                        .as_object_mut()
                        .unwrap()
                        .remove("toast");
                }
                if let Some(pg) = rq.state.get("pgproc") {
                    response["ops"] = json!([state_op(&kv, |st| {
                        st.insert("pgproc".into(), pg.clone());
                    })]);
                }
                response
            };
            if let Some(e) = got_err(&rq.provided, "proc") {
                return start_error(f(&t("svc.start_fail"), &[&e]));
            }
            let proc = got(&rq.provided, "proc");
            if proc
                .get("handle")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .is_empty()
            {
                // proc.start 没给句柄：说明它已经退出了，后面的 status 查不到。
                let (p, _) = ctx(&kv);
                return start_error(f(&t("svc.instant_exit"), &[&p.log_file]));
            }
            let mut st = json!({ "step": "report", "kv": kv, "port": port, "proc": proc });
            if let Some(pg) = rq.state.get("pgproc") {
                st["pgproc"] = pg.clone();
            }
            need(
                id,
                st,
                vec![
                    need_item(
                        "proc.status",
                        "alive",
                        json!({ "handle": proc.get("handle") }),
                    ),
                    need_item(
                        "http.text",
                        "health",
                        json!({
                            "url": format!("http://127.0.0.1:{}/health/live", port),
                            "timeout_ms": 8000
                        }),
                    ),
                ],
            )
        }

        "report" => {
            let kv = rq.state.get("kv").cloned().unwrap_or(Value::Null);
            // 只为拼日志路径；ctx 只读 kv，不会碰进程。
            let (p, _) = ctx(&kv);
            let port = rq
                .state
                .get("port")
                .and_then(|v| v.as_u64())
                .unwrap_or(DEFAULT_PORT as u64) as u16;
            let proc = rq.state.get("proc").cloned().unwrap_or(Value::Null);
            let alive = got(&rq.provided, "alive")
                .get("running")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let code = got(&rq.provided, "health")
                .get("status")
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            let pgproc = rq.state.get("pgproc").cloned().unwrap_or(Value::Null);
            let ops = vec![state_op(&kv, |st| {
                st.insert("proc".into(), proc.clone());
                if !pgproc.is_null() {
                    st.insert("pgproc".into(), pgproc.clone());
                }
            })];
            let base = json!({
                "enabled": { "start": false, "stop": true },
            });
            let mut body = base;
            let failed = !alive;
            if failed {
                // 进程立刻退出了：把日志路径交出去，让用户自己看最后几行。
                body["status"] = json!(f(&t("svc.instant_exit"), &[&p.log_file]));
                body["lamp"] = json!("err");
                body["enabled"]["stop"] = json!(false);
                body["hints"] = json!({ "hint_svc": f(&t("svc.log_hint"), &[&p.log_file]) });
            } else if code == 200 {
                body["status"] = json!(f(&t("svc.running"), &[&port.to_string()]));
                body["lamp"] = json!("ok");
                if !auto {
                    body["toast"] = json!({ "level": "info", "message": t("svc.started") });
                }
            } else {
                // 进程活着但健康检查还没好（迁移建表要几秒）：报 warn，不拦用户。
                body["status"] = json!(f(&t("svc.health_wait"), &[&code.to_string()]));
                body["lamp"] = json!("warn");
            }
            done_ops(id, ops, body)
        }

        _ => fail(id, &t("action.unknown")),
    }
}

/// 句柄随宿主重启丢了之后，按 kv 里记的 pid 收掉残留进程。
///
/// pid 是上次会话记下的，号码可能已经被无关进程复用，所以先用一次 PowerShell
/// 核对这个 pid 的映像路径：确实是本插件的程序才结束它，否则回 `SKIP` 什么都不做。
/// 认错一次就会杀掉别人的进程，代价远大于多一次 `proc.run`。
///
/// 升级流程（`update.rs`）复用同一条核验：端口有人监听、句柄却没有时，只信这个。
pub(crate) fn kill_need(key: &str, pid: u64, exe: &str, log: &str) -> Value {
    if crate::paths::is_unix_path(exe) {
        let exe = crate::cfg::sh_quote(exe);
        let script = format!(
            "WANT=$(readlink -f {exe} 2>/dev/null || printf '%s' {exe}); \
             GOT=$(readlink -f \"/proc/{pid}/exe\" 2>/dev/null || true); \
             if [ -n \"$GOT\" ] && [ \"$GOT\" = \"$WANT\" ]; then \
               kill -TERM {pid} 2>/dev/null || true; sleep 1; \
               kill -KILL {pid} 2>/dev/null || true; echo KILLED; \
             else echo SKIP; fi"
        );
        return need_item(
            "proc.run",
            key,
            json!({
                "program": "sh",
                "args": ["-c", script],
                "timeout_ms": 20000,
                "log": log,
            }),
        );
    }
    // 路径可能带空格、`$`、单引号（用户可以把数据目录放在任意位置），
    // 直接塞进单引号字符串里会被 PowerShell 解释成别的东西，必须先转义。
    let exe = crate::cfg::ps_quote(exe);
    let script = format!(
        "$p = Get-CimInstance Win32_Process -Filter 'ProcessId={pid}' -ErrorAction SilentlyContinue; \
         if ($p -and ($p.ExecutablePath -ieq {exe})) {{ \
             taskkill.exe /PID {pid} /T /F | Out-Null; 'KILLED' \
         }} else {{ 'SKIP' }}"
    );
    need_item(
        "proc.run",
        key,
        json!({
            "program": "powershell.exe",
            "args": ["-NoProfile", "-NonInteractive", "-Command", script],
            "timeout_ms": 20000,
            "log": log,
        }),
    )
}

/// 便携数据库的 `proc.start`。`keep` 与 teldrive 保持一致：随软件启停时库也必须
/// 跟着走，否则 RCGUI 退出后留一个没人管的 postgres。
///
/// `key` 由调用方给：部署流程用 `pgproc`（句柄最后写进 `kv._state.pgproc`），
/// 升级流程里临时拉起的那个库用 `pgstart`（那个库只是给健康检查用的，绝不能
/// 冒充成用户自己的库句柄）。
pub(crate) fn pg_start_need(key: &str, p: &Paths, pg_port: u16, keep: bool) -> Value {
    need_item(
        "proc.start",
        key,
        json!({
            "program": p.pg_exe(),
            "args": ["-D", p.pgdata, "-p", pg_port.to_string(), "-c", "listen_addresses=127.0.0.1"],
            "cwd": p.pg_bin(),
            "silent": true,
            "log": p.pg_log(),
            "keep_on_exit": keep,
        }),
    )
}

/// 「等便携库的端口真的通」的 `proc.run` 脚本。
///
/// 用 `@@PORT@@` 占位而不是 `format!`：脚本里全是 PowerShell 的 `{}` 与 `$`。
/// 一次调用里做有界轮询（最多 15 次，每次最多等 500ms、间隔 500ms），连上就输出
/// `PG_READY` 并退出 0，超时输出 `PG_TIMEOUT` 并退出 1 —— 升级流程只看这两行。
///
/// 这里**不能用同步的 `TcpClient.Connect`**：Windows 上连一个没在监听的本地端口，
/// 回环 SYN 要重试约 2.2 秒才返回失败（实测 2276ms）。15 次 × (2.2s + 0.5s) ≈ 40s，
/// 会先被宿主的 `timeout_ms` 杀掉，回来的是一句 `_error`，永远走不到 `PG_TIMEOUT`。
/// 改成 `ConnectAsync` + `Wait(500)`：每次尝试严格有界，最坏 15 × 1s ≈ 15s，稳在
/// 下面的 30s 预算内。
const PG_WAIT_SCRIPT: &str = r#"$ok = '0'
for ($i = 0; $i -lt 15; $i++) {
  $c = $null
  try {
    $c = New-Object Net.Sockets.TcpClient
    $t = $c.ConnectAsync('127.0.0.1', @@PORT@@)
    if ($t.Wait(500) -and $c.Connected) { $ok = '1'; break }
  } catch { }
  finally { if ($c -ne $null) { $c.Close() } }
  Start-Sleep -Milliseconds 500
}
if ($ok -eq '1') { 'PG_READY'; exit 0 } else { 'PG_TIMEOUT'; exit 1 }
"#;

const PG_WAIT_SH: &str = r#"ok=0
i=0
while [ "$i" -lt 15 ]; do
  if (command -v nc >/dev/null 2>&1 && nc -z -w 1 127.0.0.1 @@PORT@@ >/dev/null 2>&1) \
    || (command -v bash >/dev/null 2>&1 && bash -c 'exec 3<>/dev/tcp/127.0.0.1/@@PORT@@' >/dev/null 2>&1) \
    || (command -v python3 >/dev/null 2>&1 && python3 -c "import socket; s=socket.create_connection(('127.0.0.1', @@PORT@@), 0.5); s.close()" >/dev/null 2>&1); then
    ok=1
    break
  fi
  sleep 0.5
  i=$((i + 1))
done
if [ "$ok" = "1" ]; then echo PG_READY; exit 0; else echo PG_TIMEOUT; exit 1; fi
"#;

/// 等便携库端口就绪。`net.port_open` 只探一次，postgres 从起进程到能接连接
/// 要几百毫秒到几秒，按轮去探会把升级流程顶出宿主预算，所以放进一次有界轮询。
pub(crate) fn pg_port_wait_need(p: &Paths, pg_port: u16) -> Value {
    if p.unix {
        let script = PG_WAIT_SH.replace("@@PORT@@", &pg_port.to_string());
        return need_item(
            "proc.run",
            "pgwait",
            json!({
                "program": "sh",
                "args": ["-c", script],
                "timeout_ms": 30000,
            }),
        );
    }
    let script = PG_WAIT_SCRIPT.replace("@@PORT@@", &pg_port.to_string());
    need_item(
        "proc.run",
        "pgwait",
        json!({
            "program": "powershell.exe",
            "args": [
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-Command",
                script,
            ],
            // 脚本自己最坏 ~15s 就退出；这里给 30s 留足 PowerShell 启动与余量，
            // 别让宿主的超时抢在脚本输出 PG_TIMEOUT 之前把它杀掉。
            "timeout_ms": 30000,
        }),
    )
}

/// teldrive 自身的进程。keep 决定宿主退出后是否保留。
fn start_need(id: u64, kv: &Value, p: &Paths, port: u16, pgproc: &Value, keep: bool) -> Value {
    let list = vec![need_item(
        "proc.start",
        "proc",
        json!({
            "program": p.teldrive_exe(),
            "args": ["run", "--config", p.cfg],
            "cwd": p.root,
            // silent=true 时宿主用 CREATE_NO_WINDOW 起进程，不弹控制台窗口；
            // 同时必须给 log，否则 teldrive 的输出会被丢掉。
            "silent": true,
            "log": p.log_file,
            // 默认让服务活到用户主动停它为止：rclone 的 teldrive 后端全靠这个
            // 进程回话，关掉 GUI 就把它带走，正在用的挂载会立刻失效。
            // 勾了「随软件启停」则反过来，交给宿主在退出时收掉。
            "keep_on_exit": keep,
        }),
    )];
    let mut st = json!({ "step": "up", "kv": kv, "port": port });
    // 便携库的句柄要一路带到最后的 report 才写进 kv；空句柄=没起库。
    if !s(pgproc.get("handle")).is_empty() {
        st["pgproc"] = pgproc.clone();
    }
    need(id, st, list)
}

pub fn on_stop(id: u64, rq: &Rq) -> Value {
    match state_s(&rq.state, "step").as_str() {
        "" => need(
            id,
            json!({ "step": "go" }),
            vec![need_item("kv.get_all", "kv", json!({}))],
        ),

        // 有 teldrive 句柄就先交给宿主停；没有句柄（RCGUI 重启过、或者上一版把
        // proc 清成了 null）就只能按本插件路径核验着停，否则这里会直接报
        // 「找不到句柄」—— 明明进程就是本插件自己起的。
        "go" => {
            let kv = got(&rq.provided, "kv");
            let (p, port) = ctx(&kv);
            if p.root.is_empty() {
                return fail(id, &t("deploy.need_path"));
            }
            let h = handle_of(&kv);
            // 便携库才有句柄；用外部数据库时既没有也不该去停。
            let pg_portable = uses_portable_db(&kv);
            let pgh = if pg_portable {
                pg_handle_of(&kv)
            } else {
                String::new()
            };
            // 没有 teldrive 句柄时绝不先单独停库：那样 8080 还开着，下一轮复核
            // 就会如实报「端口被占用」，而这其实是插件自己没停 teldrive。一条
            // 脚本里先 teldrive 后便携库，顺序和依赖都不会反。
            if h.is_empty() {
                return need(
                    id,
                    json!({ "step": "after_fallback", "kv": kv, "port": port, "tries": 0 }),
                    vec![stop_all_fallback_need(&kv, &p, true, pg_portable)],
                );
            }
            let mut list = vec![need_item("proc.stop", "stop", json!({ "handle": h }))];
            if !pgh.is_empty() {
                list.push(need_item("proc.stop", "pgstop", json!({ "handle": pgh })));
            }
            need(
                id,
                json!({ "step": "after_handle", "kv": kv, "port": port, "tries": 0 }),
                list,
            )
        }

        // 句柄失效（RCGUI 重启后旧 handle 查不到）时自动回退到路径核验停服；
        // 两侧都真的停掉了才跳过 PowerShell，直接去复核端口。
        //
        // 便携库这一侧没有句柄也算「没停完」：它可能是本插件上一个会话起的
        // （例如重启 teldrive 时复用了已在跑的库），只有按路径扫一遍才能确认
        // 它真的不在。漏掉这一条就会留下一个没人管的 postgres.exe。
        "after_handle" => {
            let kv = rq.state.get("kv").cloned().unwrap_or(Value::Null);
            let (p, port) = ctx(&kv);
            let h = handle_of(&kv);
            let pg_portable = uses_portable_db(&kv);
            let pgh = if pg_portable {
                pg_handle_of(&kv)
            } else {
                String::new()
            };
            let td_ok = !h.is_empty() && stopped_of(&rq.provided, "stop");
            let pg_ok = !pg_portable || (!pgh.is_empty() && stopped_of(&rq.provided, "pgstop"));
            if td_ok && pg_ok {
                return probe_need(id, &kv, port, 0);
            }
            need(
                id,
                json!({ "step": "after_fallback", "kv": kv, "port": port, "tries": 0 }),
                vec![stop_all_fallback_need(
                    &kv,
                    &p,
                    !td_ok,
                    pg_portable && !pg_ok,
                )],
            )
        }

        "after_fallback" => {
            let kv = rq.state.get("kv").cloned().unwrap_or(Value::Null);
            let (_, port) = ctx(&kv);
            let tries = rq.state["tries"].as_u64().unwrap_or(0);
            probe_need(id, &kv, port, tries)
        }

        // 只认端口：taskkill 的返回码和句柄的 stopped 都可能骗人（进程已经退了
        // 也会报错），而端口开着就说明服务还活着，绝不能在这时报「已停止」。
        "verify" => {
            let kv = rq.state.get("kv").cloned().unwrap_or(Value::Null);
            let (_, port) = ctx(&kv);
            let tries = rq.state["tries"].as_u64().unwrap_or(0);
            let topen = open_of(&rq.provided, "topen");
            // 便携库只有真的关了才清句柄：还开着就说明它没被我们停掉（可能是
            // 外部实例），留着下次「停止」还能再试一次。
            let pg_gone = !uses_portable_db(&kv) || !open_of(&rq.provided, "pgopen");
            if !topen {
                let ops = vec![state_op(&kv, |st| {
                    st.insert("proc".into(), Value::Null);
                    if pg_gone {
                        st.insert("pgproc".into(), Value::Null);
                    }
                })];
                return done_ops(
                    id,
                    ops,
                    json!({
                        "status": t("svc.stopped_toast"),
                        "lamp": "ok",
                        "enabled": { "start": true, "stop": false },
                        "toast": { "level": "info", "message": t("svc.stopped_toast") },
                    }),
                );
            }
            // 刚停进程完，释放监听端口有几十毫秒的滞后：只重试一次。
            if tries == 0 {
                let (p, _) = ctx(&kv);
                let mut list = vec![
                    delay_need("delay", &p, 1),
                    need_item(
                        "net.port_open",
                        "topen",
                        json!({ "port": port, "timeout_ms": 1200 }),
                    ),
                ];
                if uses_portable_db(&kv) {
                    list.push(need_item(
                        "net.port_open",
                        "pgopen",
                        json!({ "port": pg_port_of(&kv), "timeout_ms": 800 }),
                    ));
                }
                return need(
                    id,
                    json!({ "step": "verify", "kv": kv, "port": port, "tries": 1 }),
                    list,
                );
            }
            // 重试之后端口仍通：占着端口的是别的程序，不是我们起的那个。这时
            // 只能如实说清楚，并清掉已经没用的旧句柄，让「停止」还能再点一次。
            let ops = vec![state_op(&kv, |st| {
                st.insert("proc".into(), Value::Null);
                if pg_gone {
                    st.insert("pgproc".into(), Value::Null);
                }
            })];
            let mut body = fail(id, &f(&t("svc.no_handle"), &[&port.to_string()]));
            body["ops"] = json!(ops);
            body["result"]["body"]["enabled"] = json!({ "start": false, "stop": true });
            body
        }

        _ => fail(id, &t("action.unknown")),
    }
}

pub fn on_open_dir(id: u64, rq: &Rq) -> Value {
    match state_s(&rq.state, "step").as_str() {
        "" => need(
            id,
            json!({ "step": "go" }),
            vec![need_item("kv.get_all", "kv", json!({}))],
        ),

        "go" => {
            let kv = got(&rq.provided, "kv");
            let (p, _) = ctx(&kv);
            if p.root.is_empty() {
                return fail(id, &t("deploy.need_path"));
            }
            need(
                id,
                json!({ "step": "report" }),
                vec![need_item(
                    "fs.open_dir",
                    "opened",
                    json!({ "path": p.root }),
                )],
            )
        }

        "report" => {
            if let Some(e) = got_err(&rq.provided, "opened") {
                return fail(id, &e);
            }
            done(id, json!({ "status": t("ok"), "lamp": "ok" }))
        }

        _ => fail(id, &t("action.unknown")),
    }
}
