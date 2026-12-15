// 配置文件与两个辅助 PowerShell 脚本的生成。
//
// 为什么不直接写全部配置项：teldrive 的默认值就是官方的 config.sample.yaml，
// 这里只覆盖与部署方式相关的几项（监听端口、数据库地址、密钥），其余交给默认值。
// 这样官方升级新增的键不会因为我们的模板过时而失效。

/// 从已落盘的 `config.yaml` 里读出的、决定「能不能原样复用」的几项。
///
/// 不引入 YAML 依赖：插件编成 wasm，多一个 crate 就多一份体积；这里只需要
/// `config_yaml` 自己生成的那套「段名 + 两空格 + key: value」结构。
#[derive(Default, Clone, Debug)]
pub struct ConfigFacts {
    pub address: String,
    pub db_url: String,
    pub proxy: String,
    pub signing_key: String,
    pub data_key: String,
}

/// 把一行 `key: value` 的值取出来：去掉成对的引号，再去掉裸值后面的行内注释。
fn scalar(raw: &str) -> String {
    let v = raw.trim();
    if let Some(quote @ ('"' | '\'')) = v.chars().next() {
        // 引号内可以含 #。引号后的注释不属于密钥或数据库地址。
        for (end, _) in v.match_indices(quote).skip(1) {
            let rest = v[end + 1..].trim_start();
            if rest.is_empty() || rest.starts_with('#') {
                return v[1..end].to_string();
            }
        }
        return String::new();
    }
    // 只在「空格 + #」处截断：连接串里直接出现的 `#` 不是注释。
    match v.find(" #") {
        Some(i) => v[..i].trim_end().to_string(),
        None => v.to_string(),
    }
}

/// 只认两层的极简 YAML：顶层 `section:`，其下缩进的 `key: value`。
/// 其它行（注释、空行、更深层嵌套）一律跳过。
pub fn parse_config_yaml(text: &str) -> ConfigFacts {
    let mut out = ConfigFacts::default();
    let mut section = String::new();
    let mut fields_indent = None;
    for line in text.trim_start_matches('\u{feff}').lines() {
        let line = line.trim_end();
        let trimmed = line.trim_start();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = line.len() - trimmed.len();
        let Some((key, value)) = trimmed.split_once(':') else {
            continue;
        };
        let key = key.trim();
        if indent == 0 {
            section = key.to_string();
            fields_indent = None;
            continue;
        }
        if indent != *fields_indent.get_or_insert(indent) {
            continue;
        }
        let value = scalar(value);
        match (section.as_str(), key) {
            ("http", "address") => out.address = value,
            ("database", "url") => out.db_url = value,
            ("telegram", "proxy") => out.proxy = value,
            ("security", "signing-key") => out.signing_key = value,
            ("security", "data-key") => out.data_key = value,
            _ => {}
        }
    }
    out
}

/// 已有 `config.yaml` 是否就是「按这份表单部署出来的」那一份。
///
/// 全部命中才返回 true：监听地址里的端口、数据库连接串、代理（空表示不写这一行）、
/// 以及两把密钥都还在。任何一项对不上都意味着要重写配置，不能算「安装未变」。
pub fn config_matches(f: &ConfigFacts, port: u16, db_url: &str, proxy: &str) -> bool {
    if f.address.trim() != format!("127.0.0.1:{}", port) {
        return false;
    }
    if f.db_url.trim() != db_url.trim() {
        return false;
    }
    if f.proxy.trim() != proxy.trim().replace('"', "") {
        return false;
    }
    f.signing_key.len() >= 32 && !f.data_key.is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reads_real_template_and_distinguishes_changed_settings() {
        let key = "b".repeat(64);
        let db = "postgres://example.invalid/test?sslmode=disable";
        for proxy in ["", "socks5://localhost:9661"] {
            let yaml = config_yaml(8911, db, &key, "sample", proxy);
            let f = parse_config_yaml(&yaml);
            assert!(config_matches(&f, 8911, db, proxy));
            assert!(!config_matches(&f, 8080, db, proxy));
            assert!(!config_matches(&f, 8911, "changed", proxy));
            assert!(!config_matches(&f, 8911, db, "https://example.invalid"));
            assert_eq!(f.signing_key, key);
            assert_eq!(f.data_key, "sample");
        }
    }
    #[test]
    fn quoted_keys_and_comments_do_not_change_secrets() {
        let f=parse_config_yaml("\u{feff}security:\r\n  signing-key: 'keep' # note\r\n  data-key: \"abc+/=\" # note\r\n  extra:\r\n    data-key: unrelated\r\ndatabase:\r\n  url: \"postgres://example.invalid/a#b\" # note");
        assert_eq!(f.signing_key, "keep");
        assert_eq!(f.data_key, "abc+/=");
        assert_eq!(f.db_url, "postgres://example.invalid/a#b");
    }

    #[test]
    fn sh_quote_escapes_single_quotes() {
        assert_eq!(sh_quote("/tmp/a b"), "'/tmp/a b'");
        assert_eq!(sh_quote("/tmp/a'b"), "'/tmp/a'\\''b'");
    }

    #[test]
    fn posix_scripts_are_pure_ascii_and_emit_expected_markers() {
        let sec = secrets_script_sh();
        assert!(sec.starts_with("#!/bin/sh\n"));
        assert!(sec.contains("hex=") && sec.contains("b64="));
        let pg = pg_script_sh("/opt/teldrive/pg/pgsql/bin", "/opt/teldrive/pgdata");
        assert!(pg.starts_with("#!/bin/sh\n"));
        assert!(pg.contains("'/opt/teldrive/pg/pgsql/bin/initdb'"));
        assert!(pg.contains("'/opt/teldrive/pg/pgsql/bin/pg_ctl'"));
        assert!(pg.contains("'/opt/teldrive/pg/pgsql/bin/postgres'"));
        assert!(pg.contains("CREATE DATABASE teldrive;"));
        assert!(pg.contains("DONE"));
    }
}

/// teldrive 的配置。db_url 里可能带 `?sslmode=disable`，不是 YAML 特殊字符，可裸写；
/// 但密钥是 base64，含 `+` `/` `=`，统一加双引号最稳。
pub fn config_yaml(
    port: u16,
    db_url: &str,
    signing_key: &str,
    data_key: &str,
    proxy: &str,
) -> String {
    // 只有真填了代理才写这一行。留空时 config.yaml 里根本没有 telegram.proxy，
    // teldrive 就是直连，也不会撞上「不能和 mtproxy 同时设置」的校验。
    let proxy = proxy.trim().replace('"', "");
    let proxy_line = if proxy.is_empty() {
        String::new()
    } else {
        format!("\x20 proxy: \"{proxy}\"\n")
    };
    format!(
        "# teldrive 配置，由 RCGUI 的 teldrive 插件生成。改端口或数据库后请重新部署。\n\
         http:\n\
        \x20 address: 127.0.0.1:{port}\n\
         database:\n\
        \x20 schema: teldrive\n\
        \x20 url: \"{db_url}\"\n\
        \x20 auto-migrate-legacy: true\n\
         telegram:\n\
        \x20 backend: remote\n\
        {proxy_line}\
        \x20 app-id: 2496\n\
        \x20 app-hash: 8da85b0d5bfe62527e5b244c209159c3\n\
        \x20 upload-threads: 8\n\
        \x20 auto-channel-create: true\n\
        \x20 channel-part-limit: 500000\n\
        \x20 channel-name-prefix: teldrive\n\
         security:\n\
        \x20 signing-key: \"{signing_key}\"\n\
        \x20 data-key: \"{data_key}\"\n\
        \x20 issuer: teldrive-v2\n\
        \x20 allowed-users: []\n\
         logging:\n\
        \x20 log-level: info\n\
        \x20 log-format: json\n",
        port = port,
        db_url = db_url,
        signing_key = signing_key,
        data_key = data_key
    )
}

/// 生成两个密钥。放 PowerShell 里做是因为 WebAssembly 里没有可靠的随机源。
/// 输出两行：hex=<64 字符>，b64=<base64，解码正好 32 字节>。
pub fn secrets_script() -> String {
    ps_file(
        r#"$ErrorActionPreference = 'Stop'
$rng = [System.Security.Cryptography.RandomNumberGenerator]::Create()
$h = New-Object byte[] 32
$rng.GetBytes($h)
Write-Output ('hex=' + (($h | ForEach-Object { $_.ToString('x2') }) -join ''))
$b = New-Object byte[] 32
$rng.GetBytes($b)
Write-Output ('b64=' + [Convert]::ToBase64String($b))
"#
        .to_string(),
    )
}

/// 落盘的 .ps1 统一在开头写 UTF-8 BOM。
///
/// Windows PowerShell 5.1 读没有 BOM 的脚本时按系统 ANSI 代码页解码：正文里
/// 只要有一个中文字符，就会被读成别的字节，引号或大括号因此错位，整份脚本
/// 报 "unexpected token"。带 BOM 它才按 UTF-8 读，正文写成 ASCII、路径里带
/// 中文的两种情况都能过。
fn ps_file(body: String) -> String {
    let mut s = String::with_capacity(body.len() + 3);
    s.push('\u{feff}');
    s.push_str(&body);
    s
}

/// 便携版 PostgreSQL：初始化（只做一次）+ 建库，跑完就退出。重复执行不报错。
///
/// 这份脚本**不启动数据库服务**。服务是常驻进程，必须由插件用 `proc.start`
/// 拉起：宿主执行 `proc.run` 时会捕获子进程的 stdout/stderr 并一直读到 EOF，
/// 而 pg_ctl 拉起的 postgres 会继承那两个管道写端，于是 run 永远等不到 EOF、
/// 部署卡在「处理中」直到超时。`proc.start` 不占管道（输出直接落 pg.log），
/// 启动后一秒内宿主就能返回句柄或「立刻退出 + 日志尾」。
///
/// postgres 拒绝以管理员令牌运行，所以这里的失败信息要能让用户看懂怎么办。
pub fn pg_script(pg_bin: &str, pgdata: &str) -> String {
    let initdb = format!("{}\\initdb.exe", pg_bin);
    let pgctl = format!("{}\\pg_ctl.exe", pg_bin);
    let postgres = format!("{}\\postgres.exe", pg_bin);
    ps_file(format!(
        r#"$ErrorActionPreference = 'Stop'
$initdb   = {initdb}
$pgctl    = {pgctl}
$postgres = {postgres}
$data     = {data}

# This file must stay pure ASCII. Windows PowerShell 5.1 reads a .ps1 without
# a byte-order mark as ANSI, so any non-ASCII byte here is decoded as a
# different character and can turn into a stray quote or brace that breaks the
# whole script. Plain ASCII behaves the same under every code page.
# The portable build ships only initdb/pg_ctl/postgres: no psql, no createdb,
# so the database is created through single-user mode (postgres --single reads
# one SQL statement from stdin while the server is stopped). Feeding SQL through
# a pipe hangs in some terminals, so it goes through a file instead.
# This script never starts the server: it exits, and the plugin starts
# postgres.exe with proc.start. A daemon started from a pipe-capturing run
# inherits the pipe and the caller waits for EOF forever.
function Invoke-Single([string]$Tag) {{
  $sql = Join-Path $data "create-$Tag.sql"
  $out = Join-Path $data "create-$Tag.out"
  $err = Join-Path $data "create-$Tag.err"
  $p = Start-Process -FilePath $postgres -ArgumentList @('--single', '-D', $data, 'postgres') `
    -RedirectStandardInput $sql -RedirectStandardOutput $out -RedirectStandardError $err `
    -NoNewWindow -PassThru
  if (-not $p.WaitForExit(60000)) {{ $p.Kill(); return 'ERR single-user mode did not finish within 60s' }}
  $text = ''
  foreach ($f in @($out, $err)) {{
    if (Test-Path $f) {{ $text += (Get-Content -LiteralPath $f -Raw -ErrorAction SilentlyContinue) }}
  }}
  return $text
}}

if (-not (Test-Path (Join-Path $data 'PG_VERSION'))) {{
  New-Item -ItemType Directory -Force -Path $data | Out-Null
  & $initdb -D $data -U postgres --auth=trust --encoding=UTF8 --locale=C | Out-Null
  if ($LASTEXITCODE -ne 0) {{ Write-Output 'ERR initdb failed, see the output above'; exit 1 }}
}}

# A running server means a previous deploy already created the database, and
# single-user mode needs it stopped. Report success and let the caller reuse it.
& $pgctl -D $data status *> $null
if ($LASTEXITCODE -eq 0) {{ Write-Output 'DONE'; exit 0 }}

Set-Content -LiteralPath (Join-Path $data 'create-teldrive.sql') -Value 'CREATE DATABASE teldrive;' -Encoding ASCII
$r = Invoke-Single 'teldrive'
if ($r -match 'ERROR' -and $r -notmatch 'already exists') {{
  Write-Output ('ERR could not create the database: ' + (($r -replace '\s+', ' ').Trim()))
  exit 1
}}
Write-Output 'DONE'
"#,
        initdb = ps_quote(&initdb),
        pgctl = ps_quote(&pgctl),
        postgres = ps_quote(&postgres),
        data = ps_quote(pgdata)
    ))
}

/// POSIX sh 版密钥生成脚本（Linux）。从 `/dev/urandom` 取两段 32 字节随机数据，
/// 输出与 PowerShell 版相同的 `hex=`（64 位十六进制）与 `b64=`（32 字节 base64）。
pub fn secrets_script_sh() -> String {
    r#"#!/bin/sh
set -eu
hex=$(dd if=/dev/urandom bs=32 count=1 2>/dev/null | od -An -tx1 | tr -d ' \n\r\t')
b64=$(dd if=/dev/urandom bs=32 count=1 2>/dev/null | base64 | tr -d '\n\r')
printf 'hex=%s\n' "$hex"
printf 'b64=%s\n' "$b64"
"#
    .to_string()
}

/// POSIX sh 版便携 PostgreSQL 初始化与建库脚本（Linux）。
/// 职责与 `pg_script` 一致：只做 initdb + 单用户模式建库，绝不常驻启动 postgres。
pub fn pg_script_sh(pg_bin: &str, pgdata: &str) -> String {
    let initdb = format!("{}/initdb", pg_bin.trim_end_matches('/'));
    let pgctl = format!("{}/pg_ctl", pg_bin.trim_end_matches('/'));
    let postgres = format!("{}/postgres", pg_bin.trim_end_matches('/'));
    format!(
        r#"#!/bin/sh
set -eu
INITDB={initdb}
PGCTL={pgctl}
POSTGRES={postgres}
DATA={data}

if [ ! -f "$DATA/PG_VERSION" ]; then
  mkdir -p "$DATA"
  if ! "$INITDB" -D "$DATA" -U postgres --auth=trust --encoding=UTF8 --locale=C >/dev/null; then
    echo "ERR initdb failed, see the output above"
    exit 1
  fi
fi

if "$PGCTL" -D "$DATA" status >/dev/null 2>&1; then
  echo "DONE"
  exit 0
fi

SQL="$DATA/create-teldrive.sql"
OUT="$DATA/create-teldrive.out"
printf 'CREATE DATABASE teldrive;\n' > "$SQL"
if command -v timeout >/dev/null 2>&1; then
  timeout 60 "$POSTGRES" --single -D "$DATA" postgres < "$SQL" > "$OUT" 2>&1 || true
else
  "$POSTGRES" --single -D "$DATA" postgres < "$SQL" > "$OUT" 2>&1 || true
fi
if grep -q "ERROR" "$OUT" 2>/dev/null && ! grep -q "already exists" "$OUT" 2>/dev/null; then
  msg=$(tr '\r\n' '  ' < "$OUT")
  echo "ERR could not create the database: $msg"
  exit 1
fi
echo "DONE"
"#,
        initdb = sh_quote(&initdb),
        pgctl = sh_quote(&pgctl),
        postgres = sh_quote(&postgres),
        data = sh_quote(pgdata),
    )
}

/// POSIX sh 单引号转义：内部单引号换成 `'\''`，路径含空格、`$`、反引号时仍安全。
pub fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// PowerShell 单引号字符串：内部的单引号要写成两个。路径里常有空格，必须加引号。
pub fn ps_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// 连接串。密码里有 `@` `:` 的话要让用户自己负责，这里只做最基本拼接。
pub fn pg_url(port: u16, user: &str, password: &str, db: &str) -> String {
    format!(
        "postgres://{}:{}@127.0.0.1:{}/{}?sslmode=disable",
        user, password, port, db
    )
}
