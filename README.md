# rcgui-plugin-teldrive

RCGUI 插件：在本机一键部署 [teldrive](https://github.com/tgdrive/teldrive) 服务器，登录 Telegram、建频道与机器人、建 teldrive 远程，最后挂载为 Windows 盘符或 Linux 本地目录。装好之后还能检查并原地升级 teldrive 本身。

## 需要什么

- Windows 10 1803 或更新，或 Linux（amd64 / arm64；便携数据库与安装包解压需要系统 `tar` 命令）。
- RCGUI 能加载 WASI 插件（`plugins/manifest.json` 里有条目）。面板分页要宿主 0.3.0 或更新，Linux 完整能力（含 `env.info.os` 与 ELF 架构校验）需要宿主 0.4.2 或更新。
- 一个 Telegram 账号，能收到验证码。
- 挂载那一步要求 RCGUI 当前连接的 rclone 带 `teldrive` 后端 —— 原版 rclone 没有，得用 tgdrive 的 fork。插件在创建远程前会先向 rclone 要一次后端列表，缺后端时不会硬建，而是把三条可选做法写在面板上。

## 0.5.0

**原生支持 Linux（amd64 / arm64）**，`config.json` 平台声明改为 `"platform": "any"`：

- **路径与可执行文件**：根据根目录 / 宿主数据目录自动识别 POSIX (`/`) 与 Windows (`\`) 路径；Linux 下使用 `bin/teldrive`、`bin/rclone`、`pg/pgsql/bin/{postgres,initdb,pg_ctl}` 与 `scripts/{secrets,pg}.sh`，解压/替换后自动 `chmod +x`。
- **一键部署与便携 PostgreSQL**：Linux 自动拉取 `teldrive-<ver>-linux-{amd64,arm64}.tar.gz`、`rclone-v1.76.0-linux-{amd64,arm64}.zip` 与 Zonky `embedded-postgres-binaries-linux-{amd64,arm64v8}-17.6.0.jar`，用 POSIX `sh` 脚本生成密钥与初始化数据库，并兼容系统 `docker` 与 `sleep`。
- **安全停服与原地升级**：Linux 兜底停服与按 PID 停服通过 `sh` 核验 `/proc/<pid>/exe` 精确匹配本插件路径（绝不误杀外部进程）；升级自动拉取 `-linux-{amd64,arm64}.tar.gz` 并配合宿主 `fs.pe_info`（PE/ELF）核验架构，健康检查与端口等待改用有界 POSIX `sh` 轮询。
- **Linux FUSE 挂载**：挂载位置同时支持 Windows 盘符（`T:`）与 Linux 绝对目录（如 `/mnt/teldrive`），Linux 下跳过仅限 Windows 的 `cmount` 标签检查。

## 0.4.3

**检测与更新 teldrive 版本**：维护页的「检查新版本」现在按**本机 exe 自己报的版本**判断，不再只信 kv 里记的号。

- 打开面板时（开关 `auto_check_update`，默认开）自动查一次上游：距上次检查满 24 小时才查，网络失败静默退避 1 小时，不弹错误、不把面板染红、也不写假的版本号。
- 「检查新版本」只读：release 接口、版本探测、官方 `teldrive_checksums.txt` 全在内存里比对，一个字节都不落盘。0.4.2 里那个把校验文件写进 RCGUI 工作目录的相对路径 `tmp` 缺陷已经修掉。
- 本机已经是最新时，校验文件取不到也只报「已是最新」（绿灯），不会误报成「没有可信校验、不自动安装」；确实有新版且校验文件返回非 200 时，`{1}` 里直接写明 `HTTP <状态码>`。
- 升级流程也把校验文件改成内存读取（`http.text`），少一次落盘、少一轮宿主调用。最坏路径（按 pid 核验停服 + 临时起停便携库 + 完整回滚）仍压在 16 轮以内。
- 顶部公共检查区（每一页都看得到）新增「teldrive 版本」：有可信新版时黄灯显示 `2.0.14 → 有新版 2.0.19（前往「维护」页升级）`，已是最新时显示版本号。
- 重启 RCGUI 后句柄丢了也能升级：只要 kv 里还记着 pid，先用 `Get-CimInstance` 核对映像路径确实是本插件的 `teldrive.exe` 才结束它，再复探端口确认关闭；核对不上就拒绝，绝不按 pid 猜着杀。
- 升级与回滚重启后把新进程的 `pid` 一起写回 kv，下次重启 RCGUI 后「停止」还停得掉。
- 新部署默认版本升到 `2.0.19`（官方 release 附 `teldrive_checksums.txt`）。

**「停止」按钮真的停得掉了**

- 旧逻辑把「有句柄」当成唯一出路：句柄随 RCGUI 重启失效后 `proc.stop` 停不掉，插件却照样清空 `proc`/`pgproc` 并报「已停止」，下次再点就只剩「找不到该进程的句柄」这一句。现在句柄失效会自动回退到按路径核验的兜底停服，`proc` 是 `null` 时也不再直接报错。
- 兜底停服只认本插件自己的那两个映像路径（`<数据目录>\bin\teldrive.exe`、`<数据目录>\pg\pgsql\bin\postgres.exe`），先停 teldrive、再停便携 PostgreSQL（先 `pg_ctl stop -m fast`，剩下的 postmaster 与 `--forkchild` 工作进程再 `taskkill`）。别的目录、别的程序的同名进程一概不碰。
- 结论只认端口：端口确实关了才写「已停止」并清句柄；端口被外部程序占着时如实报错、保留「停止」按钮，绝不谎报成功。
- 「传输代理」保存后的重启走同一条路：旧句柄失效或没有句柄时也能停掉旧进程再按新配置重启，端口仍被占着就照实说新配置没生效。
- 单侧缺句柄也不会漏停：便携库里 `pgproc` 是 `null` 时补一条只停库的兜底脚本；`proc` 是 `null` 而 `pgproc` 还在时，同一条脚本先停 teldrive 再停库，绝不先单独停库把 8080 晾在那儿。
- 停止最多 6 轮（最坏路径：旧句柄失效 + 回退兜底脚本 + 1 次端口重试），远低于宿主的 16 轮预算。

## 0.4.2

已有用户升级前请先备份数据并完全退出 RCGUI，保留原插件目录和其中的 `config.yaml`、`kv.json`、`bin`、`pg`、`pgdata`。手动更新插件时只覆盖 `config.json`、`main.wasm` 和 `check.sha256`。RCGUI 0.3.7 的 ZIP 升级会整体替换插件目录，默认数据位于该目录时请勿卸载或整目录替换。

**一键部署** 先检查所选目录的 `bin` 和根目录，复用已有的 Teldrive、rclone 和便携 PostgreSQL，仅下载缺少的组件。配置未变时保留原文件、密钥和已记录的版本。已运行的服务只做健康检查。改端口或数据库前请先停服务。配置无法读取或已有数据库缺少原密钥时，先恢复备份。

**随软件启停** 位于「部署 → 服务」，默认关闭。勾选后，已部署服务会随 RCGUI 启动。真正退出时，宿主清理由本次会话启动的 Teldrive 和便携 PostgreSQL。外部数据库及已在运行的外部进程不受影响。最小化到托盘不会触发退出。开关立即保存，已运行的服务要点一次「停止」再点「启动」，才能采用新的退出设置。

**宿主兼容性**　RCGUI 原始提交 `d00d52c` 在连接 rclone 成功后会跳过自启动。请同时使用配套宿主补丁，或使用已经支持在连接成功时分发 `plugin_setting.on_start = "autostart"` 的宿主。单装插件即可修复重复下载。

不用申请 `api_id` / `api_hash`：teldrive 的 `telegram.app-id` / `app-hash` 是写死在 `src/cfg.rs` 里的常量（跟官方示例配置一致），要换就改那两行。

## 面板分页

宿主 0.3.0 起才认 `plugin_setting.pages`；本插件用它把控件分到五页，切页不触发任何插件动作，表单里填的东西也不会丢：

| 页 | 里面有什么 |
| --- | --- |
| 部署 / Deployment | 数据目录、HTTP 端口、数据库方式与连接串、一键部署、启动/停止、随软件启停 |
| Telegram 登录 / Telegram sign-in | 扫码登录、验证码登录、两步验证密码、退出登录 |
| 频道与机器人 / Channel and bots | 建频道、选频道、加机器人 token、选/删机器人 |
| 远程挂载 / Remote and mount | 远程名、盘符、创建远程、挂载、卸载、传输代理 |
| 维护 / Maintenance | 当前版本、最新版本、打开时自动检测新版本、检查新版本、升级 teldrive |

顶部那行状态、进度条、校验表是公共控件，故意不挂 page，所以在任何页都看得到。同一行的按钮始终在同一页（`line` 不跨页），否则宿主会把一行拆成两行。

宿主还不认识 `pages` 时（0.3.0 以前），这些 `page` 字段会被忽略，所有控件平铺在一页，功能不受影响。

## 装上它

```powershell
cd scripts
pwsh ./pack.ps1          # 构建 → dist/teldrive-0.4.3.zip，并打印 zip 的 sha256
```

把打印出来的 id / 版本 / sha256 抄进本体仓库的 `plugins/manifest.json`。`sha256` 必须用 Release 正文里那一串：宿主校验的是整包，而本地打的 zip 与 CI 打的 zip 压缩时间戳不同，`main.wasm` 也不保证逐字节一致（构建环境不同），整包哈希必然对不上——以 Release 里那个为准。

```json
{
  "id": "teldrive",
  "name": "teldrive",
  "repo": "https://github.com/h897105167/rcgui-plugin-teldrive",
  "tag": "v0.4.3",
  "asset": "teldrive-0.4.3.zip",
  "sha256": "打包脚本打印的那串",
  "dir": "teldrive"
}
```

然后在本体里跑 `scripts/fetch_plugins.ps1` 拉包，重启 RCGUI，插件面板里就会出现「teldrive」。

## 第一次跑

1. **部署页**：数据目录（默认在 RCGUI 数据目录下）、HTTP 端口 8080、数据库端口 5432。
2. **数据库**：默认「便携数据库」；手上已经有 PostgreSQL（本机、服务器或云数据库）就选「已有数据库」并把连接串贴上去，一个字节都不用下载；「自动」按本机 5432 → docker → 便携版这个顺序挑。
3. 点 **一键部署**。全新安装会下载 Teldrive、rclone 和所选的便携数据库，生成密钥并启动服务。再次部署只补齐缺件。随后检查 `/health/ready`，最多重试 3 次。
4. **Telegram 登录页**：填国际格式手机号（`+8613800138000`）→ 发送验证码 → 提交验证码；开了两步验证的账号会再要一次密码。登录成功后插件顺手建一个 API key，它的 secret 就是后面远程用的 `api_key`。
5. **频道与机器人页**：频道名留空就用默认名；机器人 token 要先在 [@BotFather](https://t.me/BotFather) 里 `/newbot` 建好，每行一个粘进来。
6. **远程挂载页**：远程名默认 `teldrive`，盘符默认 `T:`（填 `t`、`T:\`、`t:/` 都行）→ 创建远程 → 挂载。

## 升级 teldrive

维护页的「检查新版本」只读，不碰任何文件：它去 `api.github.com/repos/tgdrive/teldrive/releases/latest` 取最新 tag，按本机架构挑 `teldrive-<版本>-windows-amd64.zip` 或 `-arm64.zip`，再把同一次 release 里的 `teldrive_checksums.txt` 取到内存里比对 sha256；同时跑一次 `teldrive.exe version`，用盘上真实的版本判断「有没有新版」。整个过程零写盘。「升级 teldrive」才会真的动手，顺序是：

1. 再查一次 release，并探测本机 `bin\teldrive.exe version`（8 秒超时）：真实版本不比上游新就什么都不做。探测失败才回退 kv 里记的版本 → 内置默认版本。
2. 下载 zip 到 `<数据目录>\tmp\`，同一轮里用 `http.text` 把官方校验文件读进内存（不落盘），用宿主算出的 zip sha256 跟里面那一行比对；校验文件取不到、HTTP 非 200、没有这一行、或者 sha256 不一致，都直接停下。这一步不会停服务，也不会碰 exe。
3. 解压到 `<数据目录>\tmp\unpack\`，找出 `teldrive.exe`，记下它的 sha256，检查 PE 头与架构（读不出架构就中止，不猜）。
4. 复制成 `bin\teldrive.new.exe`，再算一次它的 sha256，必须与第 3 步那个相同。这里比的是「解包出来的」和「复制到位的」两个 exe；安装包的 sha256 只在第 2 步跟校验文件比。
5. 把当前的 `bin\teldrive.exe` 备份成 `bin\teldrive.exe.bak`。
6. 停掉**本插件这一次启动的** teldrive：句柄还在就交给宿主停；句柄随 RCGUI 重启丢了（kv 里还留着上次记下的 pid）则先用 `Get-CimInstance` 核对映像路径，只结束确实是本插件 `teldrive.exe` 的那个 pid，再复探端口确认已经关掉。两样都没有才拒绝，见下面第二条硬规矩。
7. 便携数据库是停着的话（点过「停止」，它会把 teldrive 和 `postgres.exe` 一起停掉），先把库临时拉起来再继续：`proc.start` 起 `postgres.exe`（`keep_on_exit=false`），再用一次 PowerShell 有界 TCP 轮询等 5432 真的能连上（最多 15 次，每次用 `ConnectAsync` 最多等 500ms、间隔 500ms，输出 `PG_READY` / `PG_TIMEOUT`，整体 `timeout_ms` 30 秒）。为什么不用同步 `Connect`：Windows 上连一个没在监听的本地端口要重试 ~2.2 秒才失败，15 次会超过宿主的超时、回来的只有一句 `_error`。库起不来或端口一直等不到就带着「没能临时拉起便携 PostgreSQL」回滚，绝不把新版起在一个连不上库的环境里陪跑。库本来就开着（升级前服务在跑）就完全跳过这一步，绝不重复起第二个 postgres。
8. 把 `teldrive.new.exe` 覆盖到 `bin\teldrive.exe`，用原来的参数（`run --config <数据目录>\config.yaml`）重新启动。启动后先问一次 `proc.status`，确认这个句柄对应的进程还活着；宿主没给句柄就直接报错说明现状，且不回滚 —— 那时 exe 已是新版，回滚会再起一份旧进程抢同一个端口。
9. 在一次调用里轮询 `http://127.0.0.1:<端口>/health/ready`：最多 20 次、每次间隔 1.5 秒、单次请求 4 秒超时。200 才算成功，然后清掉 zip、解压目录、`teldrive.new.exe` 与 `teldrive.exe.bak`。
10. 升级前是停着的，健康检查通过后再停回去（先停 teldrive、再停临时拉起的便携库），并告诉你"已升级、服务仍按原来的停止状态"。

任何一步失败都会拆开做回滚：先停掉这次启动的进程，再把 `.bak` 复制回 `bin\teldrive.exe`，最后按升级前的状态决定要不要用原参数重启。**升级前服务本来就在跑、只是库端口探测没通时，临时补起的库在回滚期间要留着**——`rb_start` 重启旧版就靠它，停掉的话旧版一起来就 `5432 connection refused` 退出、回滚直接失败；这时库的句柄与 pid 会写回 `pgproc`（`proc_state(&handle, pid)`，与部署流程的 `pgproc` 结构一致），之后点「停止」还收得掉它。升级前服务是停的，回滚才会把临时库一并停掉。回滚的每一步都看结果：`proc.stop` 回 `stopped:false` 也算没停成功，那就不会去覆盖一个还在运行的 exe；复制回去之后要重算 sha256，跟备份对不上就报「备份是 A、恢复后是 B」。哪一步没成功就照实说"没恢复成功、需要手动处理"，不会只写一句"已回滚"。真的重启成功了，新进程的句柄和 `pid` 都会写回 kv —— 否则用户下次点停止，插件认不出这个进程。回滚一律弹红色 toast，`cur_version` / `deployed_version` 回填升级前的真实版本、`latest_version` 才是新版，并且**不清空** `upd`、返回 `enabled:{check_update:true,update:true}`，看清原因后可以直接再点一次升级。临时库要是停不掉，句柄与 pid 会留在 `pgproc` 里，点「停止」还收得掉它。`pgdata\`、`config.yaml`、session、机器人 token 全程不碰。

三条硬规矩：

- 上游 release 里没有 `teldrive_checksums.txt`，或者校验文件里没有这个 zip 的那一行：不安装，面板上直接说“拿不到可信校验值”。宿主下载器返回的 sha256 与校验文件不一致时同样不安装。任何一环拿不到 sha256（包括解包后的 exe）都算失败，不当成"跳过"。
- 端口通着但宿主不认识本插件的进程句柄：说明这个 teldrive 是别人（或你手动）起的，插件拒绝替换，请你自己先停。插件不会按历史 pid 去杀进程（pid 会被系统复用，杀错就是别人的进程）；确实要用 pid 时，先用 `Get-CimInstance` 核对那个 pid 的映像路径就是本插件的 `teldrive.exe` 才动手。如果它就是本插件起的、只是句柄随 RCGUI 重启丢了，先点一次「停止」再点「升级 teldrive」。
- 升级操作只替换 `bin\teldrive.exe`。已有可用程序时，「一键部署」会保留本地版本。
- 便携 PostgreSQL 只在升级需要时被**临时**拉起（`keep_on_exit=false`），健康检查结束或回滚时一定停掉；外部数据库（`db_mode = existing`）一个字节都不碰，也不会替你去停别人的 PostgreSQL。

`fs.rename` 在宿主里不存在，所以替换实际是「复制覆盖 + 复核 sha256」，不是原子 rename。覆盖前已经停服并做了备份，最坏情况是被占用失败，那时插件会回滚并说明。轮次（宿主 `method: "request"` 的预算是 16 轮）：停止态 + 便携库未启 + 成功 14 轮；停止态 + 健康检查失败回滚 14 轮；运行态复用已开的库 13 轮；运行态 + 回滚 15 轮；按 pid 核验停服 + 回滚 16 轮 —— 最坏路径也塞得进去。

## 权限

`config.json` 声明的能力：`kv` `fs` `http` `proc` `net` `rclone` `env`。实际用到的操作：

| 能力 | 用来做什么 |
| --- | --- |
| `kv` | 记住部署位置、端口、数据库方式、登录态、频道/机器人选择、挂载点、升级检查结果 |
| `fs` | 建目录、解压、复制（部署与升级的备份/替换）、读配置文件、删临时文件、打开数据目录 |
| `http` | 官方 release API、官方校验文件（内存读取）、zip 下载、本机 `127.0.0.1` 的 teldrive API 与健康检查 |
| `proc` | 起/停 teldrive 与便携 PostgreSQL、`teldrive.exe version` 探真实版本、`tar.exe` 解压、核对 pid 后 `taskkill` 收尾、`ping` 当 sleep |
| `net` | 探测端口是否已被占用（判断服务是否在跑、判断是不是别人起的） |
| `rclone` | 建远程、挂载、卸载，以及创建前查询后端列表 |
| `env` | 取数据目录、架构、是否提权 |

升级只从 `github.com/tgdrive/teldrive` 与 `api.github.com` 取文件，不需要额外能力，也不会把安装命令交给 shell 执行。

## 限制与失败时的行为

- 挂载、卸载、建远程都通过 `rclone.call` 打到 **RCGUI 当前连着的那个 RC 端点**，插件不自己起 rclone 进程。那个 rclone 不是 fork 时，插件在创建远程前就会提示缺后端，并给出三条做法：用本插件部署（自带 fork）、把主程序用的 rclone 路径指向已有部署里的 `bin\rclone.exe`、或者自己起一个带 teldrive 的 rclone 让 RCGUI 连上。插件不会为了这件事再起第二个内核。
- 便携 PostgreSQL 是从 Maven Central 下的 22 MB 精简包（只有 `initdb`/`pg_ctl`/`postgres` 三个程序，没有 `psql`），解压后约 97 MB；建库走 `postgres --single` 单用户模式。它以非管理员身份运行，提权环境下会直接拒绝启动。
- 数据库方式选「已有数据库」时只要求填连接串，插件不会去探测远端端口，连不通由健康检查报出来（日志里会有驱动的错误原文）。
- 频道与机器人依赖 Telegram 侧的状态：频道名重复、token 无效都由 teldrive 的服务端错误说了算，插件只转达。
- 升级只跟踪官方 release 的最新版，不做降级，也不支持测试版（prerelease）。
- 只支持 Windows；不负责申请 `api_id`/`api_hash`，也不改你的 rclone 全局配置之外的东西。

## 开发

```powershell
cargo fmt
cargo test
cargo check --target wasm32-wasip1
cargo build --release --target wasm32-wasip1   # → target/wasm32-wasip1/release/main.wasm
pwsh scripts/pack.ps1 -SkipBuild               # 只重新打包，不重新编译
```

插件是 WASI 程序：宿主把请求 JSON 写进 stdin，插件把应答 JSON 写到 stdout。一次操作可以要求宿主先做若干件事（读 kv、下载、运行命令…），宿主把结果回填后再调一次，默认最多 16 轮（`update` 这类动作 32 轮）。协议细节见本体的 `docs/PLUGIN.md`。

构建完成后，在仓库根目录用 Node.js 20 或更高版本运行 `node scripts/check-deploy.mjs`。脚本运行实际 WASM，模拟文件、网络、数据库和进程能力，检查部署动作、重复启动、健康检查、升级与回滚，以及 0.4.3 的版本探测、零落盘检查、按 pid 核验停服、自动检测节流，和「停止」的有效句柄 / 失效句柄回退 / `proc: null` 兜底 / 外部占用端口拒绝谎报、代理改完后的重启。不会连接实际服务。

```
src/main.rs    WASI 入口、manifest、按 action 分发
src/deploy.rs 一键部署状态机（探测本地文件 → 按需补齐 → 启动或复用 → 健康检查）
src/update.rs 检查与原地升级（下载 → 校验 → 备份 → 停服 → 替换 → 起服 → 有界轮询健康检查，必要时逐步回滚）
src/svc.rs    启停服务、面板刷新
src/store.rs  Telegram 登录、建频道、加机器人
src/rc.rs     建 remote、挂载、卸载，创建前的后端探测
src/api.rs    teldrive HTTP 调用与鉴权头
src/cfg.rs    config.yaml 与连接串拼装
src/paths.rs  数据目录布局
src/proto.rs  need/ops 应答与 kv 读写
src/i18n.rs   zh/en 文案
```

## 在 GitHub 上构建

`.github/workflows/ci.yml` 每次推送、每个 PR，以及每天 19:38 UTC（北京时间 03:38）都会跑一遍：格式、wasm 目标编译、测试、`config.json` 自检。依赖或 runner 镜像哪天变了，没人推代码也会在这里露出来。

只要 zip、不想在本机装 Rust 与 wasm 目标：手动跑 **release**（`Actions` → `release` → `Run workflow`，选分支），产物是 artifact `plugin-package`，里面是 `dist/teldrive-<版本>.zip`。手动跑不会建 Release —— 那一步只对 `v*` tag 生效。

## 许可

MIT，见 [LICENSE](LICENSE)。
