// 所有会变化的文件都放在一个根目录下，根目录由面板上的「数据目录」决定，
// 留空时用 <RCGUI 数据目录>/plugins/teldrive（env.info.data_dir 给的就是前者）。
//
// Windows 与 Linux 共用同一份目录树，仅路径分隔符与可执行文件扩展名随宿主区分：
//
//   root/
//     bin/teldrive(.exe)        服务端
//     bin/rclone(.exe)          带 teldrive 后端的 fork
//     tmp/                      下载与解压的临时区，部署成功后清空
//     scripts/secrets.(ps1|sh)  生成 signing-key / data-key
//     scripts/pg.(ps1|sh)       便携版 PostgreSQL 的初始化与建库（不负责启动服务）
//     logs/teldrive.log         proc.start 的日志
//     logs/pg.log               postgres 自己的日志
//     pg/pgsql/...              便携版 PostgreSQL 解压结果
//     pgdata/                   initdb 生成的集群目录
//     config.yaml               teldrive 配置

pub struct Paths {
    pub unix: bool,
    pub root: String,
    pub bin: String,
    pub tmp: String,
    pub scripts: String,
    pub logs: String,
    pub pg: String,
    pub pgdata: String,
    pub cfg: String,
    pub log_file: String,
}

/// 以 `/` 开头的绝对路径一律按 POSIX（Linux）处理；其余（含盘符路径、空串）按 Windows 处理。
pub fn is_unix_path(path: &str) -> bool {
    path.trim_start().starts_with('/')
}

// 插件的 wasm 是 wasm32-wasip1（类 Unix），PathBuf 拼出来的分隔符总是 `/`。
// Windows 上与 `D:\teldrive` 混在一起会变成 `D:\teldrive/bin/teldrive.exe`，所以
// Windows 路径统一换成 `\`；Linux 路径则保持纯粹的 `/`。
fn join_sep(base: &str, parts: &[&str], unix: bool) -> String {
    let sep = if unix { '/' } else { '\\' };
    let mut out = if unix {
        let trimmed = base.trim_end_matches('/');
        if trimmed.is_empty() && base.starts_with('/') {
            "/".to_string()
        } else {
            trimmed.to_string()
        }
    } else {
        base.replace('/', "\\").trim_end_matches('\\').to_string()
    };
    for part in parts {
        let clean = if unix {
            part.trim_matches('/')
        } else {
            part.trim_matches(['\\', '/'])
        };
        if clean.is_empty() {
            continue;
        }
        if !out.is_empty() && !out.ends_with(sep) {
            out.push(sep);
        }
        if unix {
            out.push_str(clean);
        } else {
            out.push_str(&clean.replace('/', "\\"));
        }
    }
    out
}

impl Paths {
    pub fn new(root: &str) -> Self {
        let unix = is_unix_path(root);
        let trimmed = root.trim_end_matches(['\\', '/']);
        let root = if unix {
            if trimmed.is_empty() {
                "/".to_string()
            } else {
                trimmed.to_string()
            }
        } else {
            trimmed.replace('/', "\\")
        };
        Paths {
            unix,
            bin: join_sep(&root, &["bin"], unix),
            tmp: join_sep(&root, &["tmp"], unix),
            scripts: join_sep(&root, &["scripts"], unix),
            logs: join_sep(&root, &["logs"], unix),
            pg: join_sep(&root, &["pg"], unix),
            pgdata: join_sep(&root, &["pgdata"], unix),
            cfg: join_sep(&root, &["config.yaml"], unix),
            log_file: join_sep(&root, &["logs", "teldrive.log"], unix),
            root,
        }
    }

    /// root 为空时回落到 RCGUI 数据目录里的固定子目录。
    pub fn resolve(data_dir: &str, form_root: &str) -> Self {
        let root = if form_root.trim().is_empty() {
            let unix = is_unix_path(data_dir);
            join_sep(data_dir, &["plugins", "teldrive"], unix)
        } else {
            form_root.trim().to_string()
        };
        Paths::new(&root)
    }

    pub fn join_path(&self, dir: &str, name: &str) -> String {
        join_sep(dir, &[name], self.unix)
    }

    pub fn teldrive_bin_name(&self) -> &'static str {
        if self.unix {
            "teldrive"
        } else {
            "teldrive.exe"
        }
    }

    pub fn rclone_bin_name(&self) -> &'static str {
        if self.unix {
            "rclone"
        } else {
            "rclone.exe"
        }
    }

    pub fn teldrive_exe(&self) -> String {
        join_sep(&self.bin, &[self.teldrive_bin_name()], self.unix)
    }

    pub fn rclone_exe(&self) -> String {
        join_sep(&self.bin, &[self.rclone_bin_name()], self.unix)
    }

    pub fn root_teldrive(&self) -> String {
        join_sep(&self.root, &[self.teldrive_bin_name()], self.unix)
    }

    pub fn root_rclone(&self) -> String {
        join_sep(&self.root, &[self.rclone_bin_name()], self.unix)
    }

    pub fn teldrive_stage(&self) -> String {
        let name = if self.unix {
            "teldrive.new"
        } else {
            "teldrive.new.exe"
        };
        join_sep(&self.bin, &[name], self.unix)
    }

    pub fn teldrive_bak(&self) -> String {
        let name = if self.unix {
            "teldrive.bak"
        } else {
            "teldrive.exe.bak"
        };
        join_sep(&self.bin, &[name], self.unix)
    }

    pub fn secrets_script(&self) -> String {
        let name = if self.unix {
            "secrets.sh"
        } else {
            "secrets.ps1"
        };
        join_sep(&self.scripts, &[name], self.unix)
    }

    pub fn pg_script(&self) -> String {
        let name = if self.unix { "pg.sh" } else { "pg.ps1" };
        join_sep(&self.scripts, &[name], self.unix)
    }

    /// 便携版 PostgreSQL 的解压目录（`<root>/pg/pgsql`）。
    pub fn pg_pgsql(&self) -> String {
        join_sep(&self.pg, &["pgsql"], self.unix)
    }

    /// 便携版 PostgreSQL 的 bin 目录：tar 把 txz 解到 `pg/pgsql` 下，所以是 `pg/pgsql/bin`。
    pub fn pg_bin(&self) -> String {
        join_sep(&self.pg, &["pgsql", "bin"], self.unix)
    }

    /// 数据库服务本身。插件用 `proc.start` 拉起它，所以要有单独的路径。
    pub fn pg_exe(&self) -> String {
        let name = if self.unix {
            "postgres"
        } else {
            "postgres.exe"
        };
        join_sep(&self.pg_bin(), &[name], self.unix)
    }

    pub fn initdb_exe(&self) -> String {
        let name = if self.unix { "initdb" } else { "initdb.exe" };
        join_sep(&self.pg_bin(), &[name], self.unix)
    }

    pub fn pg_ctl_exe(&self) -> String {
        let name = if self.unix { "pg_ctl" } else { "pg_ctl.exe" };
        join_sep(&self.pg_bin(), &[name], self.unix)
    }

    pub fn pg_version_file(&self) -> String {
        join_sep(&self.pgdata, &["PG_VERSION"], self.unix)
    }

    /// 数据库服务的输出。postgres 把它当 stdout/stderr 追加，起来失败的原因都在里面。
    pub fn pg_log(&self) -> String {
        join_sep(&self.logs, &["pg.log"], self.unix)
    }

    /// 扫码登录用的二维码图片。面板的 `kind:"image"` 控件按这个路径读盘显示，
    /// 所以必须落在磁盘上；每次扫码都覆盖同一个文件，宿主的图片缓存不会跟着换。
    pub fn qr_png(&self) -> String {
        join_sep(&self.root, &["login-qr.png"], self.unix)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_windows_paths() {
        let p = Paths::resolve("C:\\data", "");
        assert!(!p.unix);
        assert_eq!(p.root, "C:\\data\\plugins\\teldrive");
        assert_eq!(
            p.teldrive_exe(),
            "C:\\data\\plugins\\teldrive\\bin\\teldrive.exe"
        );
        assert_eq!(
            p.rclone_exe(),
            "C:\\data\\plugins\\teldrive\\bin\\rclone.exe"
        );
        assert_eq!(
            p.pg_exe(),
            "C:\\data\\plugins\\teldrive\\pg\\pgsql\\bin\\postgres.exe"
        );
        assert_eq!(
            p.secrets_script(),
            "C:\\data\\plugins\\teldrive\\scripts\\secrets.ps1"
        );
        assert_eq!(
            p.pg_script(),
            "C:\\data\\plugins\\teldrive\\scripts\\pg.ps1"
        );
        assert_eq!(
            p.teldrive_stage(),
            "C:\\data\\plugins\\teldrive\\bin\\teldrive.new.exe"
        );
        assert_eq!(
            p.teldrive_bak(),
            "C:\\data\\plugins\\teldrive\\bin\\teldrive.exe.bak"
        );
    }

    #[test]
    fn resolves_linux_paths() {
        let p = Paths::resolve("/home/alice/.config/rcgui", "");
        assert!(p.unix);
        assert_eq!(p.root, "/home/alice/.config/rcgui/plugins/teldrive");
        assert_eq!(
            p.teldrive_exe(),
            "/home/alice/.config/rcgui/plugins/teldrive/bin/teldrive"
        );
        assert_eq!(
            p.rclone_exe(),
            "/home/alice/.config/rcgui/plugins/teldrive/bin/rclone"
        );
        assert_eq!(
            p.pg_exe(),
            "/home/alice/.config/rcgui/plugins/teldrive/pg/pgsql/bin/postgres"
        );
        assert_eq!(
            p.initdb_exe(),
            "/home/alice/.config/rcgui/plugins/teldrive/pg/pgsql/bin/initdb"
        );
        assert_eq!(
            p.pg_ctl_exe(),
            "/home/alice/.config/rcgui/plugins/teldrive/pg/pgsql/bin/pg_ctl"
        );
        assert_eq!(
            p.secrets_script(),
            "/home/alice/.config/rcgui/plugins/teldrive/scripts/secrets.sh"
        );
        assert_eq!(
            p.pg_script(),
            "/home/alice/.config/rcgui/plugins/teldrive/scripts/pg.sh"
        );
        assert_eq!(
            p.teldrive_stage(),
            "/home/alice/.config/rcgui/plugins/teldrive/bin/teldrive.new"
        );
        assert_eq!(
            p.teldrive_bak(),
            "/home/alice/.config/rcgui/plugins/teldrive/bin/teldrive.bak"
        );
    }
}
