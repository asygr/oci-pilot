# OCI Pilot

**面向多账号规模设计的甲骨文云（Oracle Cloud Infrastructure）全功能控制面板、智能抢机引擎、Telegram Bot 与 CLI 工具**

基于 **Rust（Axum + Tokio + Reqwest + 纯 Rust RSA-SHA256 签名）** 与 **React 19（Vite + TypeScript + Tailwind CSS）** 构建。单二进制后端，内置分层 TTL 磁盘缓存与加密存储，零 Python / OCI-CLI / Redis 外部依赖。

[![Telegram 交流群](https://img.shields.io/badge/Telegram-交流群-26A5E4?logo=telegram&logoColor=white)](https://t.me/+6OfNXhLtEpAyZmU1)

![OCI Pilot 概览](docs/screenshots/01-overview.png)

---

## 界面预览

> **ARM 免费额度**：永久免费账号每月 1,500 OCPU 小时 + 9,000 GB 小时（一直开着 2C/12G）；按量付费（PAYG）账号每月 3,000 OCPU 小时 + 18,000 GB 小时（一直开着 4C/24G）。前者读账号的服务限额，后者读 Oracle 官方价目表。试用账号按到期后能留下的 2C/12G 计算。

### 1. 多账号管理（永久免费 / 30 天试用倒计时 / PAYG / 注册时间 / 分组 / 批量运维）
支持自动同步租户名、登录邮箱、注册时间与号龄、订阅区域；支持按分组、状态、额度、账号类型筛选，以及批量设分组、批量分配代理池、批量同步、批量探活、批量放通安全组、导出 CSV。

![租户账号管理](docs/screenshots/02-accounts.png)

### 2. 全局账号范围切换（全部账号 / 按分组 / 单号）
账号达到十几个甚至几十个时，可通过顶部全局范围选择器按「全部账号」「自定义分组」或「单个账号」即时切换，全站列表与配额同步联动。

![全局范围切换](docs/screenshots/08-scope-picker.png)

### 3. 跨账号实例管理
聚合展示范围内所有账号和区域的实例，支持一键换公网 IP、一键开启 IPv6、在线升降配（Flex）、重装系统、串口救砖、开关机、复制 SSH Config 与导出 CSV；异常账号错误自动折叠汇总，不刷屏。

![跨账号实例管理](docs/screenshots/03-instances.png)

### 4. 引导卷与多账号 200 GB 免费存储配额
按账号读取 Oracle 给出的免费存储额度（引导卷和块存储共用，目前 200 GB），默认采用**紧凑告警模式**（自动突出超额、接近上限和加载失败账号，正常账号可按需展开滚动查看），支持在线扩容、快照备份以及**一键批量删除孤立引导卷释放额度**。

![引导卷与多账号配额](docs/screenshots/04-boot-volumes.png)

### 5. 多账号智能抢机引擎（Grabber）
支持 ARM（`VM.Standard.A1.Flex`：1C6G / 2C12G / 4C24G）与 AMD（`VM.Standard.E2.1.Micro`），支持多账号并发抢机、全可用域轮询、规格自动降级（Fallback）、`429 TooManyRequests` 指数退避、随机抖动，以及**抢到后一条龙自动放通全端口 + 自动开启 IPv6**。

![抢机任务](docs/screenshots/05-grabber.png)

### 6. 出站流量 & 本月账单费用汇总
监控每个账号与实例的本月出站流量（Always Free 每号 10 TB/月）；同时接入 OCI Usage API 展示各账号本月费用与分服务明细。

![出站流量与本月账单](docs/screenshots/06-traffic-cost.png)

### 7. 跨账号审计日志与服务限额
支持一次扫描全部账号的根区间 API 写操作审计日志，自动高亮敏感事件（增删 API 密钥、修改安全规则、删除实例等）并支持导出 CSV；服务限额页支持全账号聚合查看各区域配额与余量。

![审计日志](docs/screenshots/07-audit.png)

---

## 完整功能清单

### 一、多账号与集群治理
- **批量导入 & 自动补全**：支持粘贴 `~/.oci/config` + 私钥 PEM 单个或批量导入，自动调用 OCI Identity API 拉取租户名、登录邮箱、**账号注册时间（号龄）**、主区域与全部已订阅区域。
- **从控制台快捷导入**：不用手动下载私钥、复制配置。面板生成一次性导入链接（30 分钟有效、只能用一次），两种方式任选：
  - **Cloud Shell 一键命令（推荐）**：在云控制台打开 Cloud Shell 粘贴一行命令，脚本用官方 CLI 为当前用户新增一个 API 密钥并回传面板；已满 3 个密钥时停止，导入失败自动删除新密钥。需要面板有公网可达的地址。
  - **书签脚本（实验）**：在控制台「添加 API 密钥」对话框点击书签，浏览器内生成密钥对、自动填入公钥、读取配置预览并校验指纹后回传；控制台改版导致自动填写失效时可手动复制粘贴。
- **不轮询 Oracle**：后台没有任何定时查询。打开页面时才读取，结果存在 `data/cache.json`，刷新网页、重启面板都不会重新请求，点「刷新」才会；在面板里做了操作，只重新读取那个账号。账号被 Oracle 拒绝后，面板不再自动访问它。会持续访问 Oracle 的只有你自己启动的任务（抢机、刷 IP、定时备份和定时工作流）。
- **开箱即用**：创建实例和抢机按剩余免费额度预选规格与账号，没有网络时自动建好，没货自动转抢机。
- **账号类型自动识别与试用期告警**：按 Oracle 的订阅记录自动区分 `永久免费（FREE）`、`30 天试用（TRIAL，显示 Oracle 给出的到期时间）`、`按量付费（PAYG）`，刷新账号数据时顺带核对；试用期剩余 ≤ 3 天时按已保存的到期日推送提醒。
- **分组与全局范围**：支持为账号批量设置分组（如 `欧洲`、`亚洲`、`美西`），顶部范围选择器支持按全部 / 分组 / 单号即时过滤全站资源。
- **出口选择**：账号列表的「出口」列始终显示这个账号的 API 请求从哪里发出，点一下就能改：自动（账号下在线的 Agent 机器）、指定一台机器、代理、面板直连。指定的机器离线时，依次改用同账号的其他在线机器、代理、面板直连。没装 Agent 的机器可在同一处直接安装。
- **代理自动分配**：在「租户账号 → 代理池」填一次代理列表，新导入的账号自动分到用得最少的代理，也可一键补给没有代理的账号，或在「设置出口」里单独分配（先测试，连不上不保存）。
- **DD 重装系统**：实例「更多操作 → DD 重装系统」，用开源脚本 [bin456789/reinstall](https://github.com/bin456789/reinstall)：18 个 Linux 发行版任选版本（Debian、Ubuntu、Rocky、Alma、Oracle Linux、CentOS Stream、Fedora、Alpine、openSUSE、Arch、Kali、openEuler、龙蜥、OpenCloudOS、Gentoo、安同、NixOS、飞牛），也可装 Windows（11 / 10 LTSC / Server 2019–2025，需设置密码）或写入自定义镜像。Linux 新系统只能用密钥库里的密钥以 root 登录；装好后面板自动连上并重装 Agent，进度在「后台任务」。
- **Agent 监控**：装了 Agent 的机器，实例「监控」页显示 Agent 上报的 CPU / 内存 / 硬盘 / 网络（按分钟保留 7 天）以及 7 天 P95，云监控插件不可用时（例如 DD 之后）自动改用 Agent 数据。
- **接入现有机器**：不是面板创建的机器也能管。粘贴或上传一次私钥，登录成功后加密存进密钥库并绑定到该实例（按实例 OCID，换 IP 不影响），以后装 Agent、DD 重装都不用再填；也可以复制一条命令自己登录上去装，私钥不经过面板。实例列表的「接入」列显示每台机器的状态，可勾选多台一起装 Agent。需要用公网地址打开面板。
- **更换 API 密钥**：账号密钥失效时，在账号「编辑」里换一把新的即可；机器绑定、任务、自动化都保留，因此停下的抢机任务会自动继续。重复导入同一个用户也会识别为换密钥，不会多出一个账号。
- **找回登录（私钥丢了）**：生成一把新密钥，把机器的系统盘临时挂到同可用域的另一台机器上写入公钥，再装回开机。数据和公网 IP 保留，需停机几分钟；中途失败会自动装回，装不回时可在「后台任务」里点「结束救援」。
- **批量运维**：批量探活、批量同步元数据、**批量设置出口代理（支持单代理或代理池轮询分配，HTTP / HTTPS / SOCKS5）**、批量放通全部安全列表、批量创建抢机任务、导出账号 CSV。
- **健康检查历史**：记录每个账号最近 30 次检查结果、响应延迟与连续失败次数，落盘保存至 `data/health_history.json`。

### AI 接入（MCP）
在「系统 → AI 接入」点一下生成命令，粘贴到电脑终端，Claude Code、Codex 或其他支持 MCP 的 AI 就能直接操作面板，电脑上不用装别的东西。
- **能做什么**：查账号、机器、负载、费用、流量、额度、审计日志；开关机、创建、抢机、升降配、换 IP、刷 IP、放行端口、备份、装 Agent、执行命令、重装、删除。
- **先问你**：删除、重装、执行命令，以及超出免费额度、付费规格等可能花钱的操作不会直接执行，要你在面板点「批准」（会推送到通知渠道，1 小时内有效）。执行命令可以在接入时设为不用每次批准。
- **看不到凭据**：私钥、面板密码、API 密钥、代理密码都不会给 AI。接入令牌只能用于 AI 接口，可设为只能查看，随时断开；每次操作都有记录。
- 接口地址是 `面板地址/api/mcp`（Streamable HTTP，`Authorization: Bearer 令牌`）。

### 二、计算与抢机引擎
- **智能抢机引擎**：
  - 支持 ARM Flex（1C6G / 2C12G / 4C24G 自定义）与 AMD Micro，支持自动降级规格列表。
  - 自动发现区域内所有可用域（AD）并轮询，遇到 `429` 自动指数退避（120s → 240s → 480s → 960s），支持自定义间隔与随机抖动。
  - 支持选择 SSH 密钥与 Cloud-init 开机脚本。
  - **抢机成功一条龙**：可选抢到后自动放通安全列表全端口、自动开启 IPv6，并通过通知渠道推送实例 OCID 与公网 IP。
  - **自动接入新机器**：无论是抢到的还是直接创建的，后台都会跟进到「可以登录」为止：等开机和公网 IP、用对应私钥登录并绑定、装好 Agent，最后通知你 SSH 命令。直接创建没货时，可把同样的配置一键转为抢机任务。
  - **升降配抢机**：有些区域（尤其升级后的付费账号）直接开不出 4C24G。可选「先抢小规格（如 1C6G）→ 后台反复升配到目标规格」，支持逐级升配（每次 +1 OCPU，升成一级保留一级）；也可以在实例「调整配置」里对已有实例点「没货就一直抢」。CLI：`oci-pilot grab --account X --ocpus 1 --memory 6 --target-ocpus 4 [--step]`，或 `--resize-instance <OCID> --target-ocpus 4`。
  - 任务状态持久化至 `data/jobs.json`，服务重启自动恢复未完成的抢机任务（升降配任务会继续升配已抢到的实例，不会重复开机）。
- **SSH 密钥库**：可生成（ed25519）或导入密钥、设置项目默认密钥，账号也可以单独指定默认。创建实例和抢机按「手动选择 → 账号默认 → 项目默认」取用，都没设时沿用库里已有的（登录机器最多的那把），库里没有才自动生成。私钥加密保存，可随时导出。CLI 自动生成的私钥保存在 `data/ssh-keys/`。
- **重装与换系统盘**：可用 Oracle 或自定义镜像重装（Oracle 只允许同一种 Linux 之间更换，换其他系统用 DD 重装），也可换上引导卷备份或闲置的引导卷；失败自动装回原系统盘，可选确认新系统能登录后删除旧盘。面板重启后接着做。
- **终止时自动清理**：登录绑定、Agent 节点、相关任务一并清理；动态域名和工作流暂停并提醒改绑。
- **实例全生命周期管理**：开机、关机、重启、终结、Flex 在线升降配、重装系统（可选引导卷大小）、串口救砖（Console Connection）、进入/退出救援模式、自定义镜像制作与管理。

### 三、网络管理
- **公网 IP 运维**：一键换临时公网 IP（换完自动 TCP 探活测延迟）、**定向刷 IP（IP Hunt）**（循环更换公网 IP 直到命中指定 CIDR 网段，没命中或停止后可「接着刷」）、保留公网 IP 池申请与实例间热换绑。
- **IPv6 一键开通**：自动补齐 VCN IPv6 CIDR、子网 IPv6 CIDR、默认路由与安全规则，并为实例主网卡分配 IPv6 地址。
- **防火墙管理**：安全列表（Security Lists）入站/出站规则可视化编辑、一键放通全端口、一键初始化新账号默认网络栈（VCN + IGW + 路由表 + 公网子网）；支持网络安全组（NSG）与多网卡（VNIC）管理。

### 四、存储与备份
- **引导卷（Boot Volumes）**：多账号独立 200 GB 免费额度统计（超额/接近上限告警 + 失败账号剔除分母）、在线扩容、即时快照备份、**一键单个/批量释放未挂载的孤立引导卷**。
- **块存储卷（Block Volumes）**：数据盘创建、挂载/卸载、在线扩容与 VPU 性能调整。
- **备份与定时快照**：引导卷/块存储卷备份管理、从备份恢复、定时快照策略。
- **对象存储（Object Storage）**：跨账号 Bucket 列表、访问权限切换、文件上传/下载/重命名/建目录、预认证分享链接（PAR）与生命周期规则。

### 五、监控、费用与自动化
- **出站流量**：按账号与实例统计本月出站流量（对比 10 TB 免费额度）。
- **本月账单费用（OCI Usage API）**：按账号与服务维度拉取本月计费明细，及时发现 PAYG / 试用号意外扣费。
- **实例监控与闲置检测**：CPU / 内存 / 网络 / 磁盘监控曲线与低负载闲置判定。
- **动态域名（DDNS）**：支持 Cloudflare、阿里云 DNS、DNSPod、Namecheap，在面板里换 IP 后自动同步解析。
- **自动化工作流**：支持「账号异常」「抢机成功」「Agent 离线」「新机器可以使用了」等触发器与自定义动作联动。

### 六、治理、通知、Telegram Bot 与安全
- **服务限额 & 审计日志**：支持单号或全账号一次扫描服务限额与 API 写操作审计日志，敏感操作高亮并支持导出 CSV。
- **需要处理**：概览页汇总所有没收尾的事：密钥失效、机器停机、救援未结束、任务失败、Agent 离线、域名没有对应机器等，每条都能点到处理的地方。Telegram Bot 用 `/todo` 查看。
- **消息中心**：所有结果都记在面板右上角的铃铛里，没配置推送渠道或推送失败也不会丢，并注明哪个渠道失败、为什么。
- **多渠道通知**：支持 Telegram Bot、Bark、Server酱、PushPlus、钉钉、飞书、企业微信、通用 Webhook、SMTP 邮件。
- **Telegram Bot 交互控制**：支持 `/list`（分页展示跨账号实例与租户/区域标签）、快捷开关机、换 IP 等远程操作。
- **本地持久缓存**：零外部依赖（无需单独部署 Redis），Oracle 返回结果异步落盘至 `data/cache.json` 并长期保留（镜像/规格等目录数据 7 天刷新、错误缓存 10 分钟），页面展示数据距今时间，只有点击「刷新」才带 `?refresh=1` 重新请求 Oracle；任何成功的云端写操作都会自动失效对应账号缓存。
- **多账号请求错峰**：同一台服务器管理多个账号时，前端跨账号并发受控（最多 6 并发）且后端按账号限流（单账号最多 4 并发）并支持按账号配置独立代理或在线 Agent 出口。
- **登录保护**：首次打开面板必须先设置登录密码（未设置时所有接口都拒绝访问）；浏览器会话 7 天不用自动退出、最长 30 天；同一 IP 连续输错 5 次密码或验证码锁定 15 分钟并发送通知（在 Cloudflare Tunnel / 本机反向代理后面会识别真实访客 IP）；设置页可查看并注销登录中的设备。除快捷导入接口外不允许跨域调用。
- **自动备份**：每天把 `config.json`、`master.key` 与任务状态复制到 `data/backups/<时间>/`，保留最近 7 份，也可在「安全与备份」页立即备份。
- **安全与备份**：本地 `data/master.key` 对私钥与敏感配置进行 AES-256-GCM 加密存储；支持面板密码、TOTP 两步验证（2FA）、API Token 管理、主密钥轮换与加密配置包导出/导入。

---

## 快速开始

### 方式一：一键安装（推荐个人用户）

在一台 Linux 服务器（x86_64 或 ARM）上用 root 运行。没装 Docker 会自动安装，然后拉取镜像、启动，最后打印访问地址：

```bash
curl -fsSL https://raw.githubusercontent.com/xirichuyi/oci-pilot/main/install.sh | bash
```

- 默认安装到 `/opt/oci-pilot`、端口 `8088`、精简版。可以用环境变量修改：`OCI_PILOT_PORT=8090 OCI_PILOT_EDITION=full bash install.sh`；只给本机反向代理用时加 `OCI_PILOT_BIND=127.0.0.1`，端口不会暴露到公网（注意 Docker 映射的端口不受 ufw 防火墙管控）。
- 国内服务器安装 Docker 慢：加上 `OCI_PILOT_DOCKER_MIRROR=Aliyun`。
- 安装后管理脚本保存在 `/opt/oci-pilot/oci-pilot.sh`：`status` 查看状态，`uninstall` 卸载（默认保留数据，加 `--purge` 才删除，需要输入 yes 确认）。
- 指定版本：`OCI_PILOT_IMAGE=ghcr.io/xirichuyi/oci-pilot:0.1.0`（固定版本不会被升级）。

#### 升级

有新版本时，面板顶部会出现提示，配置了通知的话也会推送一次。升级有三种方式，都会**先备份数据，新版本启动失败自动回滚**：

1. **面板里一键升级**：「系统设置 → 版本与更新」点「升级到 vX.Y.Z」，等 1–3 分钟页面自动刷新。
2. **自动升级**：同一个地方勾选「自动升级」，每天凌晨 4–5 点检查，有新的正式版就升级，结果通过通知推送。也可以在安装时加 `OCI_PILOT_AUTO_UPGRADE=1` 直接开启，或者运行 `bash /opt/oci-pilot/oci-pilot.sh auto-upgrade on`。
3. **命令行**：`bash /opt/oci-pilot/oci-pilot.sh upgrade`。

面板跑在容器里没法升级自己，所以安装脚本会在服务器上装一个很小的「升级助手」（systemd 服务，名字是 `oci-pilot-upgrade`），面板通过数据目录里的 `updater/` 文件夹告诉它「现在升级」或「开没开自动升级」。用 0.1.0 安装的老用户运行一次命令行升级就会装上。没有 systemd 的系统只能用命令行升级。

**不用 Docker、直接跑程序的面板**（源码编译或下载程序包，用 systemd 服务管理）从 v0.4.0 起也能在面板里一键升级 / 自动升级：面板从 GitHub Release 下载对应架构的 `oci-pilot-linux-{amd64,arm64}.tar.gz`，用 `SHA256SUMS` 校验，备份数据后替换程序和 `web/dist`，再重启自己的 systemd 服务；新版本 150 秒内没正常启动会自动换回旧版本，升级后也可以在面板里一键回退到上一版。前提是服务以有写权限的用户运行、程序目录和 `web/` 可写。当前版本号显示在侧边栏底部。

镜像标签：`latest` = 最新正式版（安装和升级用的就是它），`0.2.0` / `0.2` = 指定版本，`edge` = main 分支的最新代码（未发布，尝鲜用）。不想让面板连 GitHub 检查更新，设置环境变量 `OCI_PILOT_NO_UPDATE_CHECK=1`。

### 方式二：Docker Compose 手动部署

需要已安装 Docker 和 Docker Compose。镜像同时支持 x86_64（amd64）和 ARM（arm64），不用自己编译。

```bash
mkdir oci-pilot && cd oci-pilot
curl -fsSLO https://raw.githubusercontent.com/xirichuyi/oci-pilot/main/docker-compose.yml
docker compose up -d
```

浏览器打开 `http://服务器IP:8088`，首次进入设置登录密码，然后在「租户账号 → 导入账号」导入。

- **数据**全部在当前目录的 `./data`（账号配置、主密钥、任务、每日备份），迁移或备份时整个目录一起拷走。
- **升级**：`docker compose pull && docker compose up -d`（手动部署没有升级助手，面板里只会提示新版本，不能一键升级）。
- **忘记密码**：`docker compose exec oci-pilot oci-pilot reset-password`。
- **立即备份**：`docker compose exec oci-pilot oci-pilot backup`。
- **默认是精简版**（见下文「界面模式」），在「系统设置 → 界面模式」或 compose 里的 `OCI_PILOT_EDITION` 改成完整版。
- **想从源码构建镜像**：克隆仓库后把 `docker-compose.yml` 里的 `image:` 换成 `build: .`，再 `docker compose up -d --build`。编译 Rust 至少需要 2 GB 内存，小内存 VPS 建议直接用预构建镜像。
- 没有域名时，可以打开 compose 里注释掉的 `tunnel` 服务，用 Cloudflare 临时隧道拿到一个 https 地址。

### 界面模式：精简版 / 完整版

- **精简版**：只保留日常用得到的菜单：概览、租户账号、账单与费用、实例、抢机、安全列表、保留 IP、引导卷、流量、通知、安全、AI 接入与系统设置。适合个人用户。
- **完整版**：另外还有节点控制（Agent）、SSH 密钥、后台任务（含定向刷 IP / 重装 / 救援）、块存储、卷备份、自定义镜像、对象存储、网络安全组、动态域名、工作流、服务限额、审计日志。

两种模式只是菜单不同，后端功能完全一样，随时在「系统设置 → 界面模式」切换。Docker 默认精简版，直接运行二进制默认完整版（可用环境变量 `OCI_PILOT_EDITION=lite|full` 指定默认值）。

### 方式三：从源码构建

#### 1. 构建前端与后端

```bash
# 构建 React 前端
cd web && npm install && npm run build && cd ..

# 编译 Rust 后端 + CLI
cargo build --release
```

#### 2. 启动 Web 控制面板 + API 服务

```bash
./target/release/oci-pilot serve --host 0.0.0.0 --port 8088
```

浏览器访问 `http://<你的服务器IP>:8088`，在 **租户账号** 中点击「导入账号」：可以用「从控制台快捷导入」一键完成，也可以粘贴 OCI 配置与私钥 PEM。导入后自动同步租户名、邮箱、注册时间与区域。

#### 3. systemd 常驻服务示例

```ini
[Unit]
Description=OCI Pilot Web & API Server
After=network-online.target

[Service]
Type=simple
WorkingDirectory=/opt/oci-pilot
ExecStart=/opt/oci-pilot/target/release/oci-pilot serve --host 0.0.0.0 --port 8088
Restart=always
RestartSec=5

[Install]
WantedBy=multi-user.target
```

#### 4. 忘记密码 / 备份

```bash
# 清除面板密码和两步验证、注销所有浏览器；运行中的服务 1 分钟内生效，之后打开面板重新设置密码
oci-pilot reset-password            # 加 --keep-totp 保留两步验证

# 立即备份到 data/backups/<时间>/（服务每天也会自动备份）
oci-pilot backup
```

从自动备份恢复：停止服务，把 `data/backups/<时间>/` 里的文件复制回 `data/`，再启动服务。

只在本机使用、确定不需要登录时，可以设置环境变量 `OCI_PILOT_NO_AUTH=1` 跳过首次设置密码。

#### 5. 开发

```bash
cd web
npm run dev     # 前端开发服务器，/api 自动代理到 127.0.0.1:8088
npm run lint    # ESLint
npm run build   # 类型检查 + 构建到 web/dist（后端直接托管 web/dist）

cargo clippy && cargo test
```

**手动升级源码部署**（未使用 systemd 或希望本地从源码编译时）：`git pull && (cd web && npm ci && npm run build) && cargo build --release && systemctl restart oci-pilot`。若通过 systemd 运行预编译二进制，亦可直接在面板「系统设置 → 版本与更新」一键升级。

**发布新版本**（维护者）：`scripts/release.sh 0.2.0 [更新说明.md]`。脚本会检查测试与 lint、改版本号、提交、打标签、推送，再创建 GitHub Release；标签推上去后 CI 自动构建 `0.2.0` 镜像并把 `latest` 指过去，各个面板 6 小时内就能看到新版本。

#### 6. CLI 命令行用法

```bash
# 导入账号
oci-pilot add-account --name frankfurt --config-file ~/.oci/config --key-file ~/.oci/oci_api_key.pem

# 全账号探活
oci-pilot health

# 查看免费额度使用情况
oci-pilot audit --account frankfurt

# 查看实例与公网 IP
oci-pilot instances --account frankfurt

# 一键换公网 IP
oci-pilot change-ip --account frankfurt --instance <INSTANCE_OCID>

# 一键升降配（2C12G -> 4C24G）
oci-pilot resize --account frankfurt --instance <INSTANCE_OCID> --ocpus 4 --memory 24

# 一键放通安全列表全部端口
oci-pilot open-ports --account frankfurt --security-list <SECURITY_LIST_OCID>

# 命令行启动 2C12G 抢机
oci-pilot grab --account frankfurt --ocpus 2 --memory 12 --disk 50 --interval 40
```

---

## 数据目录与安全说明

- 运行时所有本地数据保存在 `data/` 目录（已在 `.gitignore` 中排除）：
  - `data/config.json`：账号配置与系统设置（私钥经 `data/master.key` 加密存储，权限 `0600`）
  - `data/cache.json`：分层 TTL 缓存快照
  - `data/health_history.json`：账号检查历史
  - `data/jobs.json` / `data/tasks.json`：抢机与后台任务状态
  - `data/notices.json` / `data/patrol.json`：消息中心与机器、Agent 的状态记录
  - `data/backups/`：每日自动备份（保留 7 份）
- **备份**：`data/master.key` 必须和 `data/config.json` 一起备份，缺少主密钥将无法解密账号私钥。
- **公网部署建议**：首次打开时设置面板密码，并在「安全与备份」中开启 TOTP 两步验证，配合 HTTPS 反向代理（Caddy / Nginx / Cloudflare Tunnel）访问。

## License

MIT

---

社区交流：[Telegram 交流群](https://t.me/+6OfNXhLtEpAyZmU1) · [LINUX DO](https://linux.do/)

