# 更新记录

## 0.5.0

完整适配 Linux（amd64 / arm64），同时保持 Windows 行为完全兼容。

- `config.json` 平台字段改为 `"platform": "any"`，远程挂载输入支持 Windows 盘符（`T:`）或 Linux 绝对路径（如 `/mnt/teldrive`）。
- `paths.rs` 根据路径前缀自动区分 POSIX (`/`) 与 Windows (`\`) 分隔符、可执行文件名（无 `.exe`）与脚本后缀（`.sh` / `.ps1`）。
- `cfg.rs` 新增 POSIX `sh` 版 `secrets_script_sh`（`/dev/urandom` + `od` + `base64`）与 `pg_script_sh`（`initdb` + 单用户模式建库）。
- `deploy.rs` 按平台与架构选择 Linux/Windows 下载源（`teldrive-*.tar.gz`、`rclone-*-linux-*.zip`、Zonky `embedded-postgres-binaries-linux-{amd64,arm64v8}-17.6.0.jar`），使用 `tar` 解包并自动 `chmod +x`，等待与容器命令自动适配 `sleep` / `docker`。
- `svc.rs` 新增 Linux POSIX `sh` 版路径核验兜底停服（精确比对 `/proc/<pid>/exe` 与本插件可执行路径）、`pg_ctl stop -m fast`、单 PID 核验停服与有界端口等待脚本。
- `update.rs` 支持解析 Linux `-linux-{amd64,arm64}.tar.gz` 资产、`tar -xzf` 解包、自动 `chmod +x`、以及基于 `curl`/`python3`/`wget` 的有界 `sh` 健康检查轮询。
- `rc.rs` 支持 Linux 绝对路径挂载点，并在 Linux 下跳过仅适用于 Windows 的 `cmount` 构建标签检查。
- `scripts/check-deploy.mjs` 新增 Linux 全链路 WASI 端到端测试（全新便携部署、`/proc` 核验停服、`.tar.gz` 升级与回滚、Linux FUSE 挂载）。

## 0.4.3

把「维护」页的版本升级补成一套能自己判断的机制：知道自己跑的是哪个版本、什么时候该问上游、重启 RCGUI 之后还停得掉升上去的那个进程。

**真实版本探测**

- 新增 `teldrive.exe version` 探测（8 秒超时）。`check_update`、`update` 和自动检测都按本机 exe 自报的版本判断，探测失败才回退 `kv._state.version` → 内置默认版本。
- 盘上比上游还新时不再拿旧包覆盖；已经是目标版本时直接说「已是最新」，不重复下载。

**检查新版本：内存校验、零写盘**

- 修掉 0.4.2 的 `tmp` 相对路径缺陷：第一轮 `kv` 还没回来时 `root` 是空串，`Paths::new("")` 拼出来就是 `tmp`，于是校验文件被写进 RCGUI 的工作目录。现在校验文件走 `http.text` 在内存里核对，一个字节都不落盘。
- 检查从 4 轮压到 3 轮：`env.info` + `kv.get_all` + release 接口 → `fs.meta` + 版本探测 + 校验文件 → 核 SHA256 并回写 `version` 与 `upd`（含 `checked_at` / `checked_unix` / `release_url`）。
- 先判「有没有新版」再判「能不能装」：本机已是最新时，校验文件超时/非 200 也只报「已是最新」（绿灯 + info toast），不再误报「没有可信校验」；确实有新版且校验文件非 200 时，原因里直接写 `HTTP <状态码>`。
- 未部署时直接报「先部署」，不再去探测一个不存在的 exe。
- 修掉 `upd.no_checksum` 漏传 `{1}` 的问题；检查结束有明确的 toast 与 `cur_version` / `deployed_version` / `latest_version`。

**打开时自动检测**

- 维护页新增开关 `auto_check_update`（默认开，「打开时自动检测新版本」）。
- 打开面板（`state`）时，若距上次成功检查满 24 小时，就在同一轮里并行探测版本、取上游 release；有新版再补一轮官方校验文件，核过 SHA256 才写 `trusted`，结果写回 kv 并直接重画面板。
- 网络失败/超时/非 200 静默退避 1 小时：不染红面板、不弹错误 toast，也不写假的版本号。
- 只在 `bin\teldrive.exe` 确实存在时才写检查结果：exe 被删掉时不发校验文件请求、也不写 `upd`。
- 取校验文件失败（超时/非 200）只记 `err_unix` 退避 1 小时，不写 `checked_unix` —— 一次瞬时故障不会把「有新版本」锁死 24 小时。
- 宿主不给 `now`（旧宿主、只读刷新测试）或开关关闭时，一个请求都不发、一个字节都不写。

**跨页版本提示**

- 顶部公共检查区新增「teldrive 版本」，每一页都看得到：有可信新版时黄灯显示 `2.0.14 → 有新版 2.0.19（前往「维护」页升级）`；已是最新时显示版本号与「已是最新」；还没查过就只显示版本号。
- 维护页的说明文字动态显示可升级目标与上次检查时间。

**升级流程：校验文件也走内存，轮次压在 16 以内**

- `on_update` 的 `teldrive_checksums.txt` 从 `http.download` 落盘改为 `http.text` 内存读取，与检查、自动检测统一；少一次落盘，也去掉了原来的 `verify` 轮。
- 轮次：普通句柄停服 + 完整回滚 15 轮，按 pid 核验停服 + 完整回滚 16 轮 —— 宿主对面板动作的预算正好是 16 轮，最坏路径不再被超轮次中止。
- `ver` 步发现盘上已经是最新时，把探测到的真实版本与 `checked_at` / `checked_unix` 写回 kv，并同步返回 `deployed_version` 与 toast；刷新面板不再回退成旧版本号。

**重启之后仍能升级、仍能停止**

- 升级时端口有人监听但句柄已经随 RCGUI 重启丢失：若 kv 里记着 pid，先用 `Get-CimInstance` 核对映像路径确实是本插件的 `teldrive.exe` 再结束它，然后复探端口确认关闭，才替换 exe；核对不上（`SKIP`）或端口仍通时拒绝升级，绝不按 pid 猜着杀。
- 升级与回滚重启后把新进程的 `pid` 一起写回 `_state.proc`：下次 RCGUI 重启后「停止」还停得掉。
- 升级完成时同步刷新 `deployed_version` / `cur_version` / `latest_version` 并给出 toast；`upd.hint.trusted` 的占位符不再漏填。

**「停止」按钮：句柄失效不再等于停不掉**

- 修掉「点停止弹『找不到该进程的句柄（可能由外部启动），请手动结束占用端口 8080 的进程』、进程却还在跑」的根因：旧代码里 `if !h.is_empty() { proc.stop } else if tpid > 0 { kill }` 的第二个分支永远走不到（启动时句柄和 pid 总是一起写），而 `report` 步不看 `proc.stop` 的结果、也不探端口，直接把 `proc`/`pgproc` 清空并报「teldrive 已停止」—— 于是下一次点停止时句柄、pid 全空，只剩那句报错。
- `on_stop` 重写成 4 步状态机（`go` → `after_handle` → `after_fallback` → `verify`，最坏 6 轮）：有 teldrive 句柄先交给宿主停；`stopped != true` 或句柄报错时自动回退到按路径核验的兜底停服；没有 teldrive 句柄（如 `proc: null`）直接走兜底停服，不再拿空句柄去问宿主。
- 单侧缺句柄（mixed-handle）不再漏停：`mode == "portable"` 且 `pgproc == null` 时，句柄只停得掉 teldrive，收尾会再补一条只含 `PG=` 的兜底脚本停便携库（旧写法把 `pgh.is_empty()` 当成「已停」，会留下一个没人管的 `postgres.exe`）；`proc == null` 而 `pgproc` 非空时不再先单独停库——那会让 8080 继续开着、下一轮照实报「端口被占用」，而是同一条脚本里先停 teldrive 再停便携库。
- 外部数据库（`mode == "existing"`）既不发 `PG=` 段，也不会去碰别人的 PostgreSQL。
- 新增 `stop_teldrive_fallback_need` / `stop_all_fallback_need`：一条 PowerShell 里先按 `tpid` 核验 `ExecutablePath == <数据目录>\bin\teldrive.exe`，再扫同路径且命令行空或含 `config.yaml` 的进程（排除 `teldrive.exe version` 这类短命探测），逐个 `taskkill /PID … /T /F`；便携库则先 `pg_ctl.exe -D pgdata stop -m fast -t 8`，再清理仍属于 `<数据目录>\pg\pgsql\bin\postgres.exe` 的 postmaster 与 `--forkchild` 工作进程。别的目录、别的程序的同名进程一概不碰；`root` 为空时连脚本都不发。
- `verify` 只认端口：确实关闭才清 `proc`（便携库也关闭时一并清 `pgproc`）并返回 `svc.stopped_toast` + `enabled:{start:true,stop:false}`；首次仍开着就 `ping -n 2` 后复探一次；重试后端口仍被占着则如实 `fail(svc.no_handle)`、清掉失效旧句柄、保留「停止」按钮，绝不谎报「已停止」。
- `kill_need` 的路径改用 `cfg::ps_quote` 转义（数据目录可以带空格、单引号、`$`），`update.rs` 的 `KILLED`/`SKIP` 契约与「不按历史 pid 猜着杀」的红线不变。
- `on_proxy_apply` 同步修复同源缺陷：有句柄先 `proc.stop` → `after_stop`，失败自动回退 `stop_teldrive_fallback_need`；无句柄时直接走兜底停服 → `start` → `verify` 重启，端口仍被外部占用时照实报 `proxy.stop_fail`。

**停止态也能升级：便携库临时拉起、收尾必停**

- 修掉「点『停止』后再点『升级 teldrive』必然崩退回滚、面板毫无提示」的根因：「停止」会连便携 PostgreSQL 一起停掉（5432 关闭），而旧 `swapped` 步直接起新版 `teldrive.exe` 做健康检查，新版连不上库就报 `dial tcp 127.0.0.1:5432: connection refused` 立刻退出，于是每次升级都被判失败并自动回滚到 2.0.14。
- `Plan` 新增 `old_ver` / `pg_open` / `temp_pg_handle` / `temp_pg_pid` / `temp_pg_left`（都做缺省兼容）：分别记「升级前盘上的真实版本」「升级前便携库端口是否已通」「为健康检查临时拉起的库句柄与 pid」「那个库最后有没有停掉」。
- `src` 步顺带并行探一次便携库端口（`net.port_open`，key `pgport`），`stage` 步记进 `plan.pg_open`：不多占一轮。
- 便携库没起时，`swapped` 步先把库临时拉起来（`pg_start_need`，key `pgstart`，`keep_on_exit=false`）并用一次有界 PowerShell TCP 轮询等端口（`pg_port_wait_need`，key `pgwait`，最多 15 次，每次最多等 500ms、间隔 500ms，输出 `PG_READY` / `PG_TIMEOUT`），就绪后才起新版 `teldrive.exe`。库起不来或端口等不到就带着 `upd.pg_start_fail` 回滚，绝不把新版起在一个连不上库的环境里陪跑。
- **等端口必须是有界连接**：Windows 上连一个没在监听的本地端口，同步 `TcpClient.Connect` 因回环 SYN 重试要 ~2.2s 才失败（实测 2276ms），15 次 × (2.2s + 0.5s) ≈ 40s 会先被宿主 `timeout_ms` 杀掉、只回来一句 `_error`，永远走不到 `PG_TIMEOUT`。改成 `ConnectAsync` + `Wait(500)`，每次尝试严格有界（最坏 15 × 1s ≈ 15s），`timeout_ms` 提到 30000 留余量。宿主真把 `pgwait` 超时杀掉时，`pg_started` 现在会读 `provided.pgwait._error` 作为回滚原因（之前读的是空 stdout，`{0}` 是空串）。
- 收尾绝不泄漏孤儿 `postgres.exe`：升级成功且升级前是停的，同一轮里先停 teldrive（`stopnew`）再停临时库（`stoppg`）；回滚的 `rb_stop`（新进程在跑）与 `rb_copy`（新进程没起来）也同轮带一条停库；停不掉的库把句柄写回 `pgproc`，用户点「停止」还收得掉。
- **回滚期间要留着库给旧版重启**：升级前服务本来就在跑、只是库端口探测没通时（库其实还活着），`swapped` 步会临时补起库，回滚后还要靠它把旧版 `teldrive.exe` 拉起来 —— 这时候 `rb_stop` / `rb_copy` 不再停库（旧写法停库后 `rb_start` 一起来就 `5432 connection refused` 退出，回滚直接失败）。`finalize_rollback` / `rb_failed` / `started_unknown` 与 `clean` 步统一口径：`plan.was_running || plan.temp_pg_left` 时把 `temp_pg_handle` 与 `temp_pg_pid` 写回 `pgproc`（`proc_state(&handle, pid)`，与 `svc.rs` 的 `pgproc` 结构对齐）。
- 修掉「回滚等于没有反馈」：`finalize_rollback` / `rb_failed` / `started_unknown` 全部补上 `toast: {level:"err", message}`；`values.cur_version` 与 `deployed_version` 回填升级前的真实版本（`old_ver`），`latest_version` 才是新版；`finalize_rollback` 不再把 `kv._state.upd` 清成 `{}`（旧写法让宿主读不到 `trusted`、升级按钮直接置灰），并返回 `enabled:{check_update:true,update:true}`，看清原因后可以立刻重试。`started_unknown` 里临时库还在跑时，`toast.message` 与 `status` 同步换成带句柄提示的文案（之前只改了 status）。
- 升级成功后 `cleanup_need_with` 同轮追加 `fs.remove` 清掉 `bin\teldrive.new.exe` 与 `bin\teldrive.exe.bak`，不再每升一次级就在 `bin` 里永久留下约 180 MB。
- `svc.rs` 把 `uses_portable_db` / `pg_port_of` / `pg_start_need` 开放为 `pub(crate)`，并新增 `pg_port_wait_need`；`pg_start_need` 多一个 `key` 参数，部署流程仍用 `pgproc`，升级流程用 `pgstart`，临时库绝不冒充用户自己的库句柄。
- `upd.external` 补上「若它就是本插件起的，先点一次『停止』再点『升级 teldrive』」；新增中英双语的 `upd.pg_start_fail` / `upd.pg_nohandle` / `upd.pg_wait_timeout` / `upd.pg_stop_restore` / `upd.started_unknown_pg`，zh/en 键与占位符完全一致。`upd.pg_start_fail` 只描述「库没起来」本身，不再自带「原来的 exe 已恢复」—— 它会被 `rollback` 嵌进 `upd.rolled_stopped` / `upd.rolled_broken_restore` 的 `{0}`，自带那句会重复或自相矛盾。
- 轮次复核（宿主 `method:"request"` 预算 16 轮）：停止态 + 便携库未启 + 成功 14 轮；停止态 + 健康检查失败回滚 14 轮；运行态复用已开的库 13 轮；运行态 + 回滚 15 轮；按 pid 核验停服 + 回滚 16 轮，全部 ≤ 16。

**默认部署版本与工程**

- 新部署的 teldrive 默认版本升到 2.0.19（官方 release 附 `teldrive_checksums.txt`）。
- `ci.yml` 在打包校验之后新增 `node scripts/check-deploy.mjs`：用 CI 刚编出来的 wasm 真跑一遍 WASI 端到端，并上传 `dist/teldrive-*.zip`。
- 单元测试 71 条（新增 8 条：停止态便携库升级自动临时起停库、健康检查失败回滚同时停库 + err toast + 保留旧版本号与 `upd`、库起不来直接回滚且不起新版、库端口等不到时回滚并停库、`pgwait` 被宿主超时杀掉时原因非空、运行态复用已开的库不起第二个 postgres、运行态临时补库的回滚保留库并写回 `pgproc` 句柄与 pid、升级成功清掉暂存与备份），`check-deploy.mjs` 77 条场景（新增 7 条：停止态升级成功、停止态回滚、库端口等不到、`pgwait` 返回 `_error` 时原因非空、运行态复用库、临时库停不掉时保留句柄、运行态临时补库回滚后旧版重启且库仍在跑并写回 `pgproc` 的 16 轮预算）。

## 0.4.2

把 0.4.1 里做好的配置分页与 teldrive 自身升级一起发出来，另外修了两件事。

**一键部署复用本机已有文件**

- 部署前先按组件粒度探测：`bin\teldrive.exe`、`bin\rclone.exe`、便携版 `postgres.exe` 与 `pgdata\PG_VERSION`、`config.yaml`，以及 HTTP 端口。
- 已经存在的组件不再下载、不再解压；`config.yaml` 还在就不重跑 `secrets.ps1`、不重写配置，原来那两把钥匙和记录的版本号都保留。
- 本地已齐且服务端口已经通着：直接报「已在运行」，不起第二个进程，也不碰任何文件。
- 配置读不出来，或者已有数据库缺少原密钥时停下来说清楚，不猜、不覆盖。

**随软件启停**

- 部署页「服务」分组新增开关 `follow_app`（默认关闭）和配套按钮「应用启停设置」。
- `config.json` 声明 `plugin_setting.on_start = "autostart"`：开启后宿主启动时会调一次 `autostart`，把便携数据库和 teldrive 一起拉起来，且都以 `keep_on_exit = false` 启动——退出 RCGUI 时由宿主收掉。
- 5 处 `proc.start`（部署、启停、升级与回滚重启、便携数据库）统一按 `!follow_app` 传 `keep_on_exit`。
- 改开关会重启一次服务让它立刻生效；便携数据库崩溃恢复后先等端口，等不到就报错，不会硬起 teldrive。

**宿主兼容**

- RCGUI 基线 `d00d52c` 在托管内核已经连上时会跳过 `plugins::autostart`，只装本插件时「随软件启停」不会自启，需要配套的宿主补丁（宿主仓库那边单独发布，不随本插件走）。单装本插件即可修好一键部署重复下载的问题。

**工程**

- 新增 `scripts/check-deploy.mjs`：用 Node 的 WASI 冒充宿主，跑完整部署状态机与 46 条场景。
- 单元测试 32 条；`config.json` 67 个控件，`src/i18n.json` 202 条中英键完全对齐。

## 0.4.1（未单独发布，内容并入 0.4.2）

内容是配置界面分页，以及teldrive 自身版本的检查与升级；旧控件全部保留，`key` 没有改动，所以已经填过的配置在升级后继续有效。

**分页**

- `config.json` 增加 `plugin_setting.pages`：部署 / Telegram 登录 / 频道与机器人 / 远程挂载 / 维护，每个控件多一个 `page` 字段。
- 状态行、进度、校验表保持公共（不挂 `page`），在任何页都看得到。
- `line` 相同的按钮仍在同一页：宿主只合并相邻且同页的控件，跨页会被拆行。
- 切页不触发插件动作，表单内容也不会因为翻页丢掉。
- 宿主不认识 `pages` 时忽略 `page`，所有控件平铺一页，功能不变。
- 去掉 ①…⑦ 编号与多余分隔线，中英文案同步重写；补一条「前置条件」提示，说清 teldrive 后端来自 tgdrive 的 rclone fork。

**检查与升级**

- 维护页显示当前版本与最新版本，两个动作在同一行；升级不可用时按钮直接灰掉，不让人点了才失败。
- `check_update` 读 `api.github.com/repos/tgdrive/teldrive/releases/latest`，按本机架构挑 `-windows-amd64.zip` / `-arm64.zip`，再取同一次 release 的 `teldrive_checksums.txt` 记下 sha256。只读，不动任何文件。
- `update` 一次做完：下载 → 按校验文件核安装包的 sha256 → 解压找 `teldrive.exe` → 查 PE 与架构 → 复制成 `teldrive.new.exe` 并核对它与解包出来的那个 exe 逐字节一致 → 备份 `teldrive.exe.bak` 并记下它的 sha256 → 停本插件启动的进程 → 覆盖 → 用原参数重启 → 等 `/health/ready`。
- 校验失败一律中止，不做「跳过」：安装包 hash 对不上校验文件、解包 exe 与暂存 exe 不一致、拿不到 sha256、读不出 PE 架构、架构与 `env.info.arch` 不匹配。
- 只停本插件这一次启动的进程：`proc.status` 认得那个句柄而且还在跑，才算自己的。端口通着但拿不到句柄时拒绝升级，并请用户手动停掉原进程；不按历史 pid 去杀（pid 会被系统复用）。
- 健康检查在一次调用内有界轮询：最多 20 次、间隔 1.5 秒、单次请求 4 秒超时，不用启动后立刻打一次 HTTP 就判失败。整条升级 13 轮左右，回滚分支也在宿主轮数上限内（默认 16 轮，`update` 这类动作 32 轮）。
- 升级前是停着的，健康检查完就停回去；不会顺手把服务拉起来。停回去失败时状态是黄色并说明没能恢复原来的运行状态，进程句柄留在 kv 里，否则用户点「停止」会被当成外来进程拒绝。
- 失败回滚分步执行、逐步看结果：先停新进程，再把旧 exe 复制回去，然后用原参数重启。`proc.stop` 回 `stopped:false` 也算失败，不会接着去覆盖一个还在运行的 exe；复制回去的 exe 要跟备份的 sha256 一致，不一致就报出两个哈希。任何一步失败都照实说明「没恢复成功、需要手动处理」。
- 新进程起来但宿主没给句柄时，既不谎称成功也不回滚：此时 exe 已是新版，回滚会再起一份旧进程抢同一个端口。状态直接说明拿不到句柄、请手动检查进程，kv 不做任何写入。
- 升级不需要先点「检查新版本」：它自己下载校验文件核对。
- `pgdata\`、`config.yaml`、session、机器人 token 全程不碰，也不复用「一键部署」那条会重写配置的路。

**建远程前先探后端**

- `on_remote_create` 先用 `rclone.call` 打 `config/providers`，确认当前连着的 rclone 有 `teldrive` 后端再建。缺后端时面板上给三条做法（用本插件部署、把主程序用的 rclone 路径指向已有部署的 `bin\rclone.exe`、自己起 fork 让 RCGUI 连上），不会硬建然后回一句 `unknown backend`，也不会另起第二个内核。

**工程**

- 22 个测试全部通过真实的 `dispatch` 驱动状态机：成功全流程、坏包校验不碰 exe、暂存校验不符不停服务、空架构必失败、无句柄必拒绝、复制失败回滚、健康检查失败回滚、原本停止的服务保持停止、计划跨步不丢、回滚重启后句柄写回且能再升级一次、停不掉不覆盖 exe、恢复后哈希不符要报错、空句柄不回滚。
- `.github/workflows/ci.yml` 跑 `cargo fmt --check`、`cargo test`、`cargo check --target wasm32-wasip1`，并校验 `config.json` 结构（page 声明、line 不跨页、key 不重复）与中英文案键值一致。
- `release.yml` 只在打 tag 时发布，打包前先校验 tag / `config.json` / `Cargo.toml` / `Cargo.lock` 版本一致并跑格式、测试、wasm 编译；同名 Release 已存在就失败退出，不覆盖已发布资产的 sha256。手动触发只产出 artifact。
- 打包脚本给编译加了 `--remap-path-prefix`：发布的 wasm 里不再出现本机的 cargo 路径。

## 0.3.0

- 登录、频道、机器人、远程挂载拆成独立分组；便携 PostgreSQL 支持自动/已有/便携/自动四种模式。
- 部署流程加上 PE 架构校验、健康检查重试与失败提示。

## 0.2.0

- 首次可用版本：一键部署 teldrive + rclone fork、扫码或验证码登录、建远程并挂载盘符。
