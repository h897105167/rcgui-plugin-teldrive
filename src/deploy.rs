// 一键部署分批处理探测、补齐文件、启动和健康检查。完整本地安装跳过文件操作。
// 每次调用最多 16 轮，只有上轮申请的能力会出现在 provided。

use crate::cfg;
use crate::i18n::{f, t};
use crate::paths::Paths;
use crate::proto::*;
use serde_json::{json, Value};

/// 部署的 teldrive 版本。下载地址随它一起改。
pub const TELDRIVE_VER: &str = "2.0.19";

const RCLONE_VER: &str = "v1.76.0";
const PG_VER: &str = "17.6.0";

const MAX_TELDRIVE_ZIP: u64 = 100 * 1024 * 1024;
const MAX_RCLONE_ZIP: u64 = 120 * 1024 * 1024;
const MAX_PG_ZIP: u64 = 40 * 1024 * 1024;

fn norm_arch(env: &Value) -> &'static str {
    match s(env.get("arch")).to_ascii_lowercase().as_str() {
        "aarch64" | "arm64" => "arm64",
        _ => "amd64",
    }
}

fn teldrive_asset(unix: bool, arch: &str) -> (&'static str, String) {
    let arch = if arch == "arm64" { "arm64" } else { "amd64" };
    if unix {
        (
            "teldrive.tar.gz",
            format!(
                "https://github.com/tgdrive/teldrive/releases/download/{TELDRIVE_VER}/teldrive-{TELDRIVE_VER}-linux-{arch}.tar.gz"
            ),
        )
    } else {
        (
            "teldrive.zip",
            format!(
                "https://github.com/tgdrive/teldrive/releases/download/{TELDRIVE_VER}/teldrive-{TELDRIVE_VER}-windows-{arch}.zip"
            ),
        )
    }
}

fn rclone_asset(unix: bool, arch: &str) -> (&'static str, String) {
    let arch = if arch == "arm64" { "arm64" } else { "amd64" };
    let os = if unix { "linux" } else { "windows" };
    (
        "rclone.zip",
        format!(
            "https://github.com/tgdrive/rclone/releases/download/{RCLONE_VER}/rclone-{RCLONE_VER}-{os}-{arch}.zip"
        ),
    )
}

// 便携数据库用 zonky 给测试用的 PostgreSQL 构建：jar 里装着一个 txz 包，
// Windows 约 22 MB、Linux 约 15 MB。PostgreSQL 官方安装包体积大得多，对「不想装数据库」
// 的用户代价太大，所以换成这个；需要系统自带 tar 命令来解那层 txz。
fn pg_asset(unix: bool, arch: &str) -> (&'static str, String, &'static str) {
    let (artifact, txz) = if unix {
        if arch == "arm64" {
            (
                "embedded-postgres-binaries-linux-arm64v8",
                "postgres-linux-arm_64.txz",
            )
        } else {
            (
                "embedded-postgres-binaries-linux-amd64",
                "postgres-linux-x86_64.txz",
            )
        }
    } else {
        (
            "embedded-postgres-binaries-windows-amd64",
            "postgres-windows-x86_64.txz",
        )
    };
    (
        "pg.jar",
        format!(
            "https://repo1.maven.org/maven2/io/zonky/test/postgres/{artifact}/{PG_VER}/{artifact}-{PG_VER}.jar"
        ),
        txz,
    )
}

fn docker_program(p: &Paths) -> &'static str {
    if p.unix {
        "docker"
    } else {
        "docker.exe"
    }
}

fn chmod_exec_need(key: &str, paths: Vec<String>) -> Value {
    let mut args = vec!["+x".to_string()];
    args.extend(paths);
    need_item(
        "proc.run",
        key,
        json!({
            "program": "chmod",
            "args": args,
            "timeout_ms": 15000
        }),
    )
}

/// 起 teldrive 本体：端口已经通了之后的一步。
fn run_need(id: u64, st: Value, p: &Paths) -> Value {
    let st = keep(st, "step", json!("run"));
    let list = vec![need_item(
        "proc.start",
        "start",
        json!({
            "program": p.teldrive_exe(),
            "args": ["run", "--config", p.cfg],
            "cwd": p.root,
            // silent=true 时宿主用 CREATE_NO_WINDOW 起进程，不弹控制台窗口；
            // 同时必须给 log，否则 teldrive 的输出会被丢掉。
            "silent": true,
            "log": p.log_file,
            "keep_on_exit": st["keep_on_exit"]
        }),
    )];
    need(id, st, list)
}

/// `net.port_open` 的结果：宿主回 `{open: bool}`，缺这个结果就当没开。
fn is_open(provided: &Value, key: &str) -> bool {
    got(provided, key)
        .get("open")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}

/// 只在健康检查通过后合并写入，保留登录、频道和维护状态。
fn finish(id: u64, state: &Value, degraded: Option<&str>) -> Value {
    let op = state_op(&state["kv"], |out| {
        for key in [
            "root", "port", "pgport", "mode", "db_url", "proxy", "proc", "pgproc", "version",
        ] {
            out.insert(key.into(), state[key].clone());
        }
        out.insert("signing_key".into(), state["hex"].clone());
        out.insert("data_key".into(), state["b64"].clone());
    });
    let (lamp, level, msg) = if let Some(reason) = degraded {
        (
            "warn",
            "warn",
            f(&t("deploy.health_degraded"), &[&truncate(reason, 120)]),
        )
    } else if state["running"] == true {
        ("ok", "info", t("deploy.running"))
    } else if state["td"] == false {
        ("ok", "info", t("deploy.reused"))
    } else {
        ("ok", "info", t("deploy.done"))
    };
    done_ops(
        id,
        vec![op],
        json!({"status":msg,"lamp":lamp,"progress":100,
      "enabled":{"deploy":true,"start":false,"stop":true},"toast":{"level":level,"message":msg}}),
    )
}

// 同一轮的结果只能在下一轮读取。所有需要文件的步骤均由探测结果决定。
fn probe(id: u64, rq: &Rq) -> Value {
    let env = got(&rq.provided, "env");
    let kv = got(&rq.provided, "kv");
    for key in ["env", "kv"] {
        if let Some(e) = got_err(&rq.provided, key) {
            return fail(id, &e);
        }
    }
    let saved = kv_state(&kv);
    let mut root = fstr(&rq.form, "root");
    if root.is_empty() {
        root = s(saved.get("root"));
    }
    let p = Paths::resolve(&s(env.get("data_dir")), &root);
    let arch = norm_arch(&env);
    let saved_root = s(saved.get("root"));
    let same = if p.unix {
        p.root == saved_root.trim_end_matches('/')
    } else {
        p.root
            .eq_ignore_ascii_case(saved_root.replace('/', "\\").trim_end_matches('\\'))
    };
    let port = fnum(&rq.form, "port", 8080);
    let pgport = fnum(&rq.form, "pg_port", 5432);
    let mut list = Vec::new();
    for (key, path) in [
        ("td", p.teldrive_exe()),
        ("rc", p.rclone_exe()),
        ("yaml", p.cfg.clone()),
        ("td_root", p.root_teldrive()),
        ("rc_root", p.root_rclone()),
        ("pg", p.pg_exe()),
        ("initdb", p.initdb_exe()),
        ("data", p.pg_version_file()),
    ] {
        list.push(need_item("fs.meta", key, json!({"path":path})));
    }
    list.push(need_item(
        "fs.read_text",
        "config",
        json!({"path":p.cfg,"max_bytes":1048576}),
    ));
    list.push(need_item(
        "net.port_open",
        "web",
        json!({"port":port,"timeout_ms":600}),
    ));
    list.push(need_item(
        "net.port_open",
        "db",
        json!({"port":pgport,"timeout_ms":600}),
    ));
    let old_port = fnum(&kv["_state"], "port", port);
    if same && old_port != port {
        list.push(need_item(
            "net.port_open",
            "old_web",
            json!({"port":old_port,"timeout_ms":600}),
        ));
    }
    let elevated = env["elevated"] == true;
    let mode = fstr(&rq.form, "db_mode");
    if mode == "docker" || (mode == "auto" && elevated) {
        list.push(need_item(
            "proc.run",
            "docker",
            json!({"program":docker_program(&p),"args":["--version"],"timeout_ms":15000}),
        ));
    }
    let st = json!({
        "step":"plan", "root":p.root, "arch":arch, "port":port, "pgport":pgport,
        "same":same, "kv":kv, "elevated":elevated,
        "keep_on_exit":!fbool(&rq.form,"follow_app")
    });
    need(id, st, list)
}

fn plan(id: u64, rq: &Rq) -> Value {
    let m = &rq.provided;
    let mut st = rq.state.clone();
    let p = Paths::new(&state_s(&st, "root"));
    let arch = state_s(&st, "arch");
    let port = fnum(&st, "port", 8080);
    let pgport = fnum(&st, "pgport", 5432);
    let prev = if st["same"] == true {
        st["kv"]["_state"].clone()
    } else {
        Value::Null
    };
    for key in [
        "td", "rc", "yaml", "td_root", "rc_root", "pg", "initdb", "data", "web", "db", "old_web",
    ] {
        if let Some(e) = got_err(m, key) {
            return fail(id, &e);
        }
    }
    let has_config = m["yaml"]["exists"] == true;
    let raw = if has_config {
        s(m["config"].get("text"))
    } else {
        String::new()
    };
    if has_config
        && (!file_ready(m, "yaml")
            || raw.trim().is_empty()
            || got_err(m, "config").is_some()
            || m["config"]["size"].as_u64().is_some_and(|n| n > 1_048_576))
    {
        return fail(id, &t("deploy.unreadable"));
    }
    let facts = cfg::parse_config_yaml(&raw);
    let db_open = is_open(m, "db");
    let elevated = st["elevated"] == true;
    let docker = m["docker"]["code"] == 0;
    let selected = fstr(&rq.form, "db_mode");
    let old_mode = s(prev.get("mode"));
    let mode = match selected.as_str() {
        "portable" | "existing" | "docker" => selected.as_str(),
        _ if matches!(old_mode.as_str(), "portable" | "existing" | "docker") => old_mode.as_str(),
        _ if elevated && db_open => "existing",
        _ if elevated && docker => "docker",
        _ => "portable",
    };
    let portable = mode == "portable";
    let db_url = if mode == "existing" {
        let url = fstr(&rq.form, "db_url");
        if !url.is_empty() {
            url
        } else if has_config && !facts.db_url.is_empty() {
            facts.db_url.clone()
        } else if old_mode == "existing" {
            s(prev.get("db_url"))
        } else {
            String::new()
        }
    } else {
        cfg::pg_url(pgport, "postgres", "postgres", "teldrive")
    };
    if db_url.is_empty() {
        return fail(id, &t("deploy.need_db_url"));
    }
    let proxy = fstr(&rq.form, "proxy");
    // 不把手写、残缺或无法识别的配置当作一次全新安装，避免覆盖仍在使用的密钥。
    if has_config
        && (facts.address.is_empty()
            || facts.db_url.is_empty()
            || facts.signing_key.is_empty()
            || facts.data_key.is_empty())
    {
        return fail(id, &t("deploy.unreadable"));
    }
    let unchanged = has_config && cfg::config_matches(&facts, port, &db_url, &proxy);
    let running = is_open(m, "web");
    if is_open(m, "old_web") || (running && (!unchanged || !file_ready(m, "td"))) {
        return fail(id, &t("deploy.stop_first"));
    }
    if portable && elevated && !db_open && !running {
        return fail(id, &t("deploy.elevated"));
    }
    if mode == "docker" && !docker && !db_open && !running {
        return fail(id, &t("deploy.docker_missing"));
    }
    let have_data = file_ready(m, "data");
    let td = !file_ready(m, "td") && !file_ready(m, "td_root");
    let rc = !file_ready(m, "rc") && !file_ready(m, "rc_root");
    let pg = portable
        && !db_open
        && !running
        && (!file_ready(m, "pg") || (!have_data && !file_ready(m, "initdb")));
    let init = portable && !db_open && !running && !have_data;
    let mut hex = facts.signing_key;
    let mut b64 = facts.data_key;
    if hex.is_empty() {
        hex = s(prev.get("signing_key"));
    }
    if b64.is_empty() {
        b64 = s(prev.get("data_key"));
    }
    let generate = hex.is_empty() && b64.is_empty();
    if (generate && (has_config || have_data)) || (!generate && (hex.len() < 32 || b64.is_empty()))
    {
        return fail(id, &t("deploy.preserve_keys"));
    }
    st["mode"] = json!(mode);
    st["db_url"] = json!(db_url);
    st["proxy"] = json!(proxy);
    st["hex"] = json!(hex);
    st["b64"] = json!(b64);
    st["td"] = json!(td);
    st["rc"] = json!(rc);
    st["pg"] = json!(pg);
    st["init"] = json!(init);
    st["generate"] = json!(generate);
    st["write_config"] = json!(!unchanged);
    st["running"] = json!(running);
    st["db_open"] = json!(db_open);
    st["version"] = if !td && !s(prev.get("version")).is_empty() {
        prev["version"].clone()
    } else {
        json!(TELDRIVE_VER)
    };
    if running {
        st["proc"] = prev["proc"].clone();
    }
    if portable && db_open && old_mode == "portable" && prev["pgport"] == pgport {
        st["pgproc"] = prev["pgproc"].clone();
    }
    let mut tasks = Vec::new();
    if pg || generate || init || !file_ready(m, "td") || !file_ready(m, "rc") {
        for (key, dir) in [
            ("root", &p.root),
            ("bin", &p.bin),
            ("tmp", &p.tmp),
            ("scripts", &p.scripts),
            ("logs", &p.logs),
        ] {
            tasks.push(need_item("fs.mkdir", key, json!({"path":dir})));
        }
    }
    if pg {
        tasks.push(need_item("fs.mkdir", "mk_pg", json!({"path":p.pg_pgsql()})));
    }
    let (td_file, td_url) = teldrive_asset(p.unix, &arch);
    let (rc_file, rc_url) = rclone_asset(p.unix, &arch);
    let (pg_file, pg_url, _) = pg_asset(p.unix, &arch);
    for (missing, key, name, url, limit) in [
        (td, "dl1", td_file, td_url, MAX_TELDRIVE_ZIP),
        (rc, "dl2", rc_file, rc_url, MAX_RCLONE_ZIP),
        (pg, "dl3", pg_file, pg_url, MAX_PG_ZIP),
    ] {
        if missing {
            tasks.push(need_item(
                "http.download",
                key,
                json!({"url":url,"dest":p.join_path(&p.tmp, name),"max_bytes":limit}),
            ));
        }
    }
    let mut moved_bins = Vec::new();
    for (moved, key, from, to) in [
        (
            !td && !file_ready(m, "td"),
            "c1",
            p.root_teldrive(),
            p.teldrive_exe(),
        ),
        (
            !rc && !file_ready(m, "rc"),
            "c2",
            p.root_rclone(),
            p.rclone_exe(),
        ),
    ] {
        if moved {
            tasks.push(need_item("fs.copy", key, json!({"from":from,"to":to})));
            moved_bins.push(to);
        }
    }
    if p.unix && !moved_bins.is_empty() {
        tasks.push(chmod_exec_need("chmod_moved", moved_bins));
    }
    if generate {
        let script = if p.unix {
            cfg::secrets_script_sh()
        } else {
            cfg::secrets_script()
        };
        tasks.push(need_item(
            "fs.write_text",
            "w_secrets",
            json!({"path":p.secrets_script(),"text":script}),
        ));
    }
    if init {
        let script = if p.unix {
            cfg::pg_script_sh(&p.pg_bin(), &p.pgdata)
        } else {
            cfg::pg_script(&p.pg_bin(), &p.pgdata)
        };
        tasks.push(need_item(
            "fs.write_text",
            "w_pg",
            json!({"path":p.pg_script(),"text":script}),
        ));
    }
    if tasks.is_empty() {
        return place(id, st, &Value::Null);
    }
    need(id, keep(st, "step", json!("dl")), tasks)
}

fn unpack(id: u64, st: Value) -> Value {
    let p = Paths::new(&state_s(&st, "root"));
    let mut tasks = Vec::new();
    if st["td"] == true {
        let dest = p.join_path(&p.tmp, "teldrive");
        if p.unix {
            let archive = p.join_path(&p.tmp, "teldrive.tar.gz");
            tasks.push(need_item(
                "proc.run",
                "u1",
                json!({
                    "program": "sh",
                    "args": ["-c", "mkdir -p \"$1\" && tar -xzf \"$2\" -C \"$1\"", "_", dest, archive],
                    "timeout_ms": 180000
                }),
            ));
        } else {
            tasks.push(need_item(
                "fs.unzip",
                "u1",
                json!({"zip":p.join_path(&p.tmp, "teldrive.zip"),"dest":dest}),
            ));
        }
    }
    for (component, key, file, to) in [
        ("rc", "u2", "rclone.zip", p.join_path(&p.tmp, "rclone")),
        ("pg", "u3", "pg.jar", p.pg.clone()),
    ] {
        if st[component] == true {
            tasks.push(need_item(
                "fs.unzip",
                key,
                json!({"zip":p.join_path(&p.tmp, file),"dest":to}),
            ));
        }
    }
    if tasks.is_empty() {
        return prepare(id, st);
    }
    need(id, keep(st, "step", json!("unzip")), tasks)
}

fn prepare(id: u64, st: Value) -> Value {
    let p = Paths::new(&state_s(&st, "root"));
    let arch = state_s(&st, "arch");
    let mut tasks = vec![];
    if st["pg"] == true {
        let (_, _, pg_txz) = pg_asset(p.unix, &arch);
        tasks.push(need_item(
            "proc.run",
            "pgx",
            json!({
                "program": if p.unix { "tar" } else { "tar.exe" },
                "args": ["-xf", p.join_path(&p.pg, pg_txz), "-C", p.pg_pgsql()],
                "timeout_ms": 300000
            }),
        ));
    }
    for (component, key, dir_name, bin_name) in [
        ("td", "f1", "teldrive", p.teldrive_bin_name()),
        ("rc", "f2", "rclone", p.rclone_bin_name()),
    ] {
        if st[component] == true {
            tasks.push(need_item(
                "fs.find",
                key,
                json!({
                    "dir": p.join_path(&p.tmp, dir_name),
                    "name": bin_name,
                    "max_depth": 6
                }),
            ));
        }
    }
    if st["generate"] == true {
        tasks.push(script_need("secret", &p, p.secrets_script()));
    }
    if tasks.is_empty() {
        return place(id, st, &Value::Null);
    }
    need(id, keep(st, "step", json!("place")), tasks)
}

fn script_need(key: &str, p: &Paths, file: String) -> Value {
    if p.unix {
        return need_item(
            "proc.run",
            key,
            json!({"program":"sh","args":[file],"timeout_ms":600000}),
        );
    }
    need_item(
        "proc.run",
        key,
        json!({"program":"powershell.exe","args":["-NoProfile","-NonInteractive","-ExecutionPolicy","Bypass","-File",file],"timeout_ms":600000}),
    )
}

fn place(id: u64, mut st: Value, provided: &Value) -> Value {
    let p = Paths::new(&state_s(&st, "root"));
    let mut tasks = Vec::new();
    if st["pg"] == true && provided["pgx"]["code"] != 0 {
        return fail(
            id,
            &f(
                &t("deploy.untar_fail"),
                &[&s(provided["pgx"].get("stderr"))],
            ),
        );
    }
    let mut copied_bins = Vec::new();
    for (component, key, copy, to) in [
        ("td", "f1", "c1", p.teldrive_exe()),
        ("rc", "f2", "c2", p.rclone_exe()),
    ] {
        if st[component] == true {
            let from = s(provided[key].get("path"));
            if from.is_empty() {
                return fail(id, &format!("{} {}", t("deploy.step.find"), to));
            }
            tasks.push(need_item("fs.copy", copy, json!({"from":from,"to":to})));
            copied_bins.push(to);
        }
    }
    if p.unix && !copied_bins.is_empty() {
        tasks.push(chmod_exec_need("chmod_bins", copied_bins));
    }
    if st["generate"] == true {
        let out = s(provided["secret"].get("stdout"));
        for line in out.lines() {
            if let Some((k, v)) = line.trim().split_once('=') {
                if matches!(k, "hex" | "b64") {
                    st[k] = json!(v.trim());
                }
            }
        }
        if state_s(&st, "hex").len() < 32 || state_s(&st, "b64").is_empty() {
            return fail(id, &t("deploy.step.secret"));
        }
    }
    if st["init"] == true {
        tasks.push(script_need("pg", &p, p.pg_script()));
    }
    if st["mode"] == "docker" && st["db_open"] != true && st["running"] != true {
        tasks.push(need_item("proc.run","pg",json!({
            "program": docker_program(&p),
            "args":["run","-d","--name","teldrive-pg","-e","POSTGRES_PASSWORD=postgres","-e",
                "POSTGRES_DB=teldrive","-p",format!("127.0.0.1:{}:5432",fnum(&st,"pgport",5432)),"postgres:17-alpine"],
            "timeout_ms":180000
        })));
    }
    if st["write_config"] == true {
        let text = cfg::config_yaml(
            fnum(&st, "port", 8080),
            &state_s(&st, "db_url"),
            &state_s(&st, "hex"),
            &state_s(&st, "b64"),
            &state_s(&st, "proxy"),
        );
        tasks.push(need_item(
            "fs.write_text",
            "w_cfg",
            json!({"path":p.cfg,"text":text}),
        ));
    }
    if tasks.is_empty() {
        return launch(id, st);
    }
    need(id, keep(st, "step", json!("placed")), tasks)
}

fn launch(id: u64, st: Value) -> Value {
    let p = Paths::new(&state_s(&st, "root"));
    if st["running"] == true {
        let url = format!("http://127.0.0.1:{}/health/ready", fnum(&st, "port", 8080));
        return need(
            id,
            keep(st, "step", json!("health")),
            vec![need_item(
                "http.text",
                "health",
                json!({"url":url,"timeout_ms":8000}),
            )],
        );
    }
    if st["mode"] != "portable" || st["db_open"] == true {
        return run_need(id, st, &p);
    }
    let port = fnum(&st, "pgport", 5432);
    let pg = need_item(
        "proc.start",
        "pg",
        json!({"program":p.pg_exe(),"args":["-D",p.pgdata,"-p",port.to_string(),"-c","listen_addresses=127.0.0.1"],"cwd":p.pg_bin(),"silent":true,"log":p.pg_log(),"keep_on_exit":st["keep_on_exit"]}),
    );
    need(
        id,
        keep(st, "step", json!("pgwait")),
        vec![
            pg,
            need_item(
                "net.port_open",
                "open",
                json!({"port":port,"timeout_ms":3000}),
            ),
        ],
    )
}

pub fn on_deploy(id: u64, rq: &Rq) -> Value {
    let step = state_s(&rq.state, "step");
    if matches!(step.as_str(), "dl" | "unzip" | "place" | "placed") {
        if let Some(values) = rq.provided.as_object() {
            for key in values.keys() {
                if let Some(e) = got_err(&rq.provided, key) {
                    return fail(id, &format!("{} ({})", e, key));
                }
            }
        }
    }
    match step.as_str() {
        "" => need(
            id,
            json!({"step":"probe"}),
            vec![
                need_item("env.info", "env", json!({})),
                need_item("kv.get_all", "kv", json!({})),
            ],
        ),
        "probe" => probe(id, rq),
        "plan" => plan(id, rq),
        "dl" => unpack(id, rq.state.clone()),
        "unzip" => {
            if let Some(u1) = rq.provided.get("u1") {
                if u1
                    .get("code")
                    .and_then(|v| v.as_i64())
                    .is_some_and(|c| c != 0)
                {
                    return fail(
                        id,
                        &format!("{} {}", t("deploy.step.unzip"), s(u1.get("stderr"))),
                    );
                }
            }
            prepare(id, rq.state.clone())
        }
        "place" => place(id, rq.state.clone(), &rq.provided),
        "placed" => {
            if let Some(pg) = rq.provided.get("pg") {
                let log = s(pg.get("stdout")) + &s(pg.get("stderr"));
                if pg["code"] != 0
                    && !log.contains("already in use")
                    && !log.contains("already exists")
                {
                    return fail(
                        id,
                        &format!("{} {}", t("deploy.step.db"), truncate(&log, 300)),
                    );
                }
            }
            launch(id, rq.state.clone())
        }

        // 首次连接可能早于数据库恢复。最多额外等三轮，连同健康检查最多 16 轮。
        "pgwait" | "pgrecheck" => {
            let p = Paths::new(&state_s(&rq.state, "root"));
            let port = fnum(&rq.state, "pgport", 5432);
            let mut st = rq.state.clone();
            let open = is_open(&rq.provided, "open");
            if step == "pgwait" {
                if let Some(e) = got_err(&rq.provided, "pg") {
                    if !open {
                        return fail(id, &f(&t("deploy.pg_start_fail"), &[&e]));
                    }
                } else {
                    st["pgproc"] = got(&rq.provided, "pg");
                }
            }
            if open {
                return run_need(id, st, &p);
            }
            let tries = st["pgtries"].as_u64().unwrap_or(0);
            if tries >= 3 {
                let mut resp = fail(
                    id,
                    &f(&t("deploy.pg_not_ready"), &[&port.to_string(), &p.pg_log()]),
                );
                resp["ops"] = json!([state_op(&st["kv"], |out| {
                    out.insert("pgproc".into(), st["pgproc"].clone());
                    out.insert("root".into(), st["root"].clone());
                    out.insert("pgport".into(), json!(port));
                    out.insert("mode".into(), json!("portable"));
                })]);
                return resp;
            }
            st["step"] = json!("pgrecheck");
            st["pgtries"] = json!(tries + 1);
            need(
                id,
                st,
                vec![
                    crate::svc::delay_need("delay", &p, 2),
                    need_item(
                        "net.port_open",
                        "open",
                        json!({"port":port,"timeout_ms":1500}),
                    ),
                ],
            )
        }

        "run" => {
            if let Some(e) = got_err(&rq.provided, "start") {
                return fail(id, &format!("{}：{}", t("deploy.step.run"), e));
            }
            let started = got(&rq.provided, "start");
            let port = fnum(&rq.state, "port", 8080);
            let st = keep(rq.state.clone(), "step", json!("health"));
            let st = keep(st, "tries", json!(0));
            let st = keep(
                st,
                "proc",
                json!({
                    "handle": s(started.get("handle")),
                    "pid": started.get("pid").cloned().unwrap_or(Value::Null),
                }),
            );
            let list = vec![need_item(
                "http.text",
                "health",
                json!({
                    "url": format!("http://127.0.0.1:{}/health/ready", port),
                    "timeout_ms": 8000
                }),
            )];
            need(id, st, list)
        }

        "health" => {
            let p = Paths::new(&state_s(&rq.state, "root"));
            let port = fnum(&rq.state, "port", 8080);
            let tries = rq.state.get("tries").and_then(|v| v.as_u64()).unwrap_or(0);
            let health = got(&rq.provided, "health");
            let status = health.get("status").and_then(|v| v.as_u64()).unwrap_or(0);
            let text = s(health.get("body"));

            if status == 200 {
                return finish(
                    id,
                    &rq.state,
                    text.contains("degraded").then_some(text.as_str()),
                );
            }

            if tries >= 3 {
                let msg = f(
                    &t("deploy.health_fail"),
                    &[&status.to_string(), &p.log_file],
                );
                return fail(id, &msg);
            }

            // 没有 sleep 能力：Linux 用 sleep 2，Windows 用 ping 两次间隔凑两秒。
            let st = keep(rq.state.clone(), "tries", json!(tries + 1));
            let list = vec![
                crate::svc::delay_need("sleep", &p, 2),
                need_item(
                    "http.text",
                    "health",
                    json!({
                        "url": format!("http://127.0.0.1:{}/health/ready", port),
                        "timeout_ms": 8000
                    }),
                ),
            ];
            need(id, st, list)
        }

        other => fail(id, &f(&t("action.unknown"), &[other])),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_platform_download_urls() {
        let (name, url) = teldrive_asset(true, "amd64");
        assert_eq!(name, "teldrive.tar.gz");
        assert!(url.ends_with(&format!("teldrive-{TELDRIVE_VER}-linux-amd64.tar.gz")));

        let (name, url) = teldrive_asset(true, "arm64");
        assert_eq!(name, "teldrive.tar.gz");
        assert!(url.ends_with(&format!("teldrive-{TELDRIVE_VER}-linux-arm64.tar.gz")));

        let (name, url) = rclone_asset(true, "amd64");
        assert_eq!(name, "rclone.zip");
        assert!(url.ends_with(&format!("rclone-{RCLONE_VER}-linux-amd64.zip")));

        let (name, url, txz) = pg_asset(true, "amd64");
        assert_eq!(name, "pg.jar");
        assert!(url.contains("embedded-postgres-binaries-linux-amd64"));
        assert_eq!(txz, "postgres-linux-x86_64.txz");

        let (_, url, txz) = pg_asset(true, "arm64");
        assert!(url.contains("embedded-postgres-binaries-linux-arm64v8"));
        assert_eq!(txz, "postgres-linux-arm_64.txz");
    }
}
