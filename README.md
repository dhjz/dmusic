# DMusic · 本地 + WebDAV 音乐播放器

> A lightweight, pure CPU-rendered native Windows music player (~5 MB single binary, zero WebView2) built with Rust and CPUI 0.5.0, supporting local folders, WebDAV, synced lyrics, full-screen lyrics and lrclib.net lyric search.

**DMusic** 是一款纯 CPU 渲染的原生 Windows 音乐播放器（单文件约 5 MB，无 WebView2、无浏览器运行时）。支持本地文件夹与 WebDAV 双音源、同步歌词居中高亮、满屏歌词、桌面歌词、从 lrclib.net 搜索并保存歌词、在线升级与托盘常驻，自带无边框窗口、单实例唤醒等桌面化设施。仓库 `dhjz/dmusic`，版本号以 [Cargo.toml](Cargo.toml) 为准（当前 `0.3.0`）。

- GitHub 仓库：<https://github.com/dhjz/dmusic>
- Releases 下载：<https://github.com/dhjz/dmusic/releases>

## 核心功能

- **双音源曲库**：本地文件夹 + WebDAV（可配置多个），启动自动扫描，支持曲目搜索、元数据读取（lofty）与播放列表持久化；设置里「选择文件夹…」使用系统新式文件夹选择器（`IFileOpenDialog` + 文件夹模式，非旧式目录树），并记住上次所在目录（`last_pick_dir`，重启仍生效）；**歌曲标签校验与编辑**：`title`/`artist` 为 `kuwo`、`kugou`、`未知`、网址、纯符号/数字等明显脏值，或标题与歌手完全相同时，自动忽略标签并按文件名 `歌手 - 歌名` 回退解析（历史缓存同样校验）；歌曲菜单（`song_menu_track_tools`）提供「歌曲详情」与本地曲目专属的「编辑歌曲信息」（可修改标题 / 歌手 / 专辑并用 `lofty` 直接写回音频文件原始标签，无需额外依赖）、「打开文件所在目录」（`explorer.exe /select,<文件>`，打开所在文件夹并选中该文件）；编辑歌曲信息弹窗中的文件名可拖选复制（cpui `Text::selectable`）；WebDAV 曲目先流式下载缓存到本地再播放（中栏控制栏底行显示「正在缓冲 xx% · 已下载 / 总大小」，启动时按 LRU 清理，上限 3GB）。左栏歌曲列表标题行右侧与右侧播放列表 sheet 头部均有**定位按钮**（`Locate` 图标），点击把正在播放的歌曲滚动到列表视口正中间（无当前歌曲或当前歌曲不在列表 / 筛选结果中时禁用）；播放列表 sheet 每行行尾为「⋯」菜单按钮，菜单为「歌曲详情」「添加到歌单 ▸」（自定义歌单列表＋「新建歌单…」，已在该歌单中的条目打勾并禁用）、「搜索/替换歌词」「编辑歌曲信息」（本地曲目）、「打开文件所在目录」（本地曲目）与「从播放列表移除」（原行尾 × 已收进菜单，点击菜单按钮不会触发播放）；播放控制行音量滑块右侧同样有「⋯」菜单按钮（未在播放时禁用），作用于当前播放曲目，菜单项与左栏歌曲菜单一致：「歌曲详情」「添加到歌单 ▸」「搜索/替换歌词」「编辑歌曲信息」「打开文件所在目录」（后两项仅本地曲目显示）；左栏歌曲行、播放条、播放列表 sheet 三处菜单共用同一套构建逻辑；左栏歌曲列表与播放列表 sheet 均**单击不播放**，500ms 内再次单击同一首（双击）才播放；左栏双击某首歌会用当前歌单（「全部」时为整库）替换播放队列并从该曲开播（`App::last_lib_click` / `last_pl_click` 记录上次点击曲目与时间）。
- **歌单**：左侧新增歌单栏（宽 150，固定首项「全部」＝原曲库列表），主界面为两栏布局：歌单栏 150 + 歌曲列表 300 / 中栏歌词与播放控制自适应；原常驻右侧栏已移除，播放队列改为中栏控制栏按钮行最右侧「播放列表」按钮弹出的右侧 sheet（宽 384、模态、带遮罩，Esc / 点击遮罩 / 头部收起按钮关闭）。歌单栏顶部「+」内联新建（Enter 确认、失焦取消；名称去首尾空白后最多 10 个字符，不能为空 / 重名 / 叫「全部」）；鼠标悬停自定义歌单显示 `×`，点击弹危险确认框二次确认（只删歌单本身，不删歌曲文件，不影响正在播放的队列；若正在浏览它则回到「全部」）。**单击歌单只切换左侧歌曲列表，不影响播放队列**；**双击歌单**（或双击歌单内某首歌）用该歌单完整曲目替换播放队列并从首曲（或所点歌曲）开始播放，播放列表 sheet 头部显示「来自歌单「歌单名」 · N 首」，「全部」同样适用；顶部搜索词与音源筛选作用于当前歌单视图。左栏歌曲行右侧「+」改为「⋯」菜单按钮，菜单为：「歌曲详情」、「添加到歌单 ▸」（自定义歌单列表＋「新建歌单…」，已在该歌单中的条目打勾并禁用）、「从歌单移除」（仅在自定义歌单内显示，「全部」除外）、「搜索/替换歌词」（可对任意歌曲打开歌词搜索，不必是当前播放曲）、「编辑歌曲信息」与「打开文件所在目录」（后两项仅本地曲目显示，WebDAV 曲目隐藏）；格式徽标（FLAC / MP3 等）从左栏行尾挪到第二排歌手名右侧、紧挨「词」徽标，行尾留给菜单按钮；原右栏的「文件大小」胶囊改为该徽标的悬停 tooltip（`文件大小：1.2 MB（1,234,567 字节）`，大小未知时不显示）；歌曲行序号去掉圆形底并缩小为 11.5px 淡色数字（正在播放行改为小音符图标）。原右下角歌曲信息区（封面 / 歌名 / 歌手 / 品质与大小胶囊 / 编辑与打开目录按钮）已随右栏整体移除：音质、文件大小以纯文本固定并入中栏控制栏底行，其余参数在「歌曲详情」弹窗查看。歌单按「数据源键 + 路径」保存原始条目，源文件暂时离线 / 未扫描时条目保留不清空，仅显示时跳过无法解析的曲目。
- **播放引擎**：Media Foundation 后端，支持 FLAC / WAV / MP3 等常见格式、上一曲 / 下一曲、进度拖动、音量调节、列表循环 / 单曲循环 / 随机三种播放模式。
- **同步歌词**：读取歌曲同目录同名 `.lrc`，**中栏居中**显示歌词（随播放自动跟随、当前行高亮、可点击跳转；支持鼠标滚轮自由滚动，手动滚动后暂停自动跟随 6 秒再回到当前行，主窗口与满屏歌词一致；歌词头右侧 / 满屏顶栏左侧有「点击跳转」「自动滚动」两个开关按钮；中栏歌词头「歌词」右侧有 `−` / `+` 按钮调节主界面歌词字号并记录到 `config.json` 的 `mid_lyric_font_size`），封面与歌曲信息放在右下角原歌词位置；左栏有歌词的曲目第二排显示「词」标签；满屏歌词（F11 / 按钮 / 托盘）支持字号调整（24–120）、进度条、上下曲、播放暂停、点击歌词/进度条跳转。
- **歌词搜索（lrclib.net）**：无歌词的曲目可一键搜索，默认关键词「歌手 - 歌名」，按歌名相似度 0.6 + 歌手相似度 0.4 与时长 ±2 秒误差加权排序，同步歌词优先、首条标「推荐」；多条结果弹窗点选，结果缓存在内存中可重复换选，保存后写入歌曲同目录同名 `.lrc`（WebDAV 曲目写入 `data\lyrics\<id>.lrc`）。保存区提供**「繁转简」**勾选框（默认勾选，`hanconv` 繁体转简体，不改动时间戳标签）。
- **歌词搜索代理**：设置弹窗可配置访问 lrclib.net 的 HTTP 代理，默认 `http://127.0.0.1:10809`，留空直连。
- **桌面歌词（仿网易云）**：独立置顶透明第二窗口，**不进 Alt+Tab 与任务栏**（工具窗口扩展样式 + 禁止激活）；支持**双行（两行同字号）/ 单行 / 单行两列（左当前行、右下一句）**三种排版；**默认不加粗**（可开关加粗）；5 种配色（网易红 `#FC3B5B`、天际蓝、活力紫、清新绿 `#31C27C` QQ 音乐绿、暖阳橙）；**描边可开关**（默认半透明柔和灰，可选浅灰光 / 深黑影 / 白色光，不用死黑描边；白色光配浅色下一行字时自动改用中灰描边，白底上也清晰）；字号 16–96 可调，超宽自动缩字号完整显示；单行两列的**列间距可调**（滑块 0–240，默认 48 逻辑 px，两列紧挨排布、间距恒定）。歌词本身不响应双击/右键，未锁定时按住文字可拖动换位（自动记忆位置，缝隙天然穿透），锁定后整窗鼠标穿透；显示与锁定均可通过**主窗口顶栏按钮（桌面歌词开启时红框高亮、红色图标；锁定按钮固定为锁图标，锁定时高亮底色 + 主题色描边，解锁时灰色图标，不再靠锁/开锁两个图标切换）、托盘菜单（均带勾选状态）**或设置弹窗控制；与播放实时同步（**暂停保持原色不变灰**；可勾选**「暂停隐藏」**，暂停时直接关闭窗口、恢复播放自动重开）；**没点歌、满屏歌词或勾选暂停隐藏后的暂停时直接关闭桌面歌词窗口**（不显示空窗口，彻底杜绝纯黑底块），点了歌但歌词未加载或无同步歌词时显示「歌手 - 歌名」；**全屏自动隐藏**：桌面歌词开启时监听前台全屏窗口（独占全屏游戏 / 浏览器 F11 等无边框全屏 / 已知游戏进程名，且与桌面歌词在同一显示器），全屏期间临时关闭（不退出全屏不显示），退出全屏自动恢复原位置。
- **主题切换（深色 / 白色）**：主窗口支持深色（默认）与白色（网易云式浅灰白：外层 / 侧栏 `#F5F5F7`、面板与卡片 `#FFFFFF`、描边 `#E5E5EA`，强调色沿用珊瑚红 `#FF6B6B`）两套主题；顶栏『设置』左侧为主题按钮（深色时显示太阳、白色时显示月亮，tooltip 为「切换为白色主题 / 深色主题」），颜色渐变过渡、无需重启，选择立即写入 `config.json` 的 `theme` 字段并在下次启动时直接恢复（老配置缺字段按深色）。中栏歌词背景、满屏歌词背景与歌词搜索「同步」标签色均随主题适配；白色主题下左栏歌曲列表与播放列表 sheet 不再使用隔行底色与行间分隔线（白底上灰条过重），统一白底，仅保留当前播放行的淡粉高亮；左栏列表的格式徽标（FLAC / WAV 等）在原灰底胶囊在白底上显得过重，白色主题改为纯淡灰文字（无底色无圆角，悬停 tooltip 仍显示文件大小），深色主题保持原有灰底胶囊与极淡隔行底色；桌面歌词窗口仍使用其独立的配色方案，不随主窗口主题变化。
- **桌面化集成**：
  - 无边框自绘标题栏；远程会话改分辨率 / DPI 变化后若原生标题栏被系统重新画出，每帧自动检测并修复。
  - 托盘图标与右键菜单（显示隐藏 / 播放暂停 / 上下曲 / 满屏歌词 / 桌面歌词（显示勾选 + 锁定勾选） / 设置 / 检查更新 / 退出），关闭窗口可最小化到托盘。
  - 单实例互斥，二次启动唤醒已有窗口。
- **在线升级**：从 GitHub Release（或自定义镜像）检查并下载新版本，校验后由 PowerShell 脚本等进程退出、覆盖安装并重启；升级时自动保留本地 `data\config.json`、`data\list.json` 与 `data\cache.json`。
- **运行日志**：`data\logs\dmusic.log` 记录启动、配置、扫描、播放、歌词搜索与升级等关键事件，超过 2MB 自动轮转；panic 也会写入日志。

## 快捷键

| 按键 | 主界面 / 满屏歌词 | 说明 |
| :--- | :--- | :--- |
| `Space` | 播放 / 暂停 | 顶栏搜索框、歌单新建输入框聚焦或弹窗打开时不触发 |
| `←` / `→` | 快退 / 快进 ±5s | |
| `↑` / `↓` | 上一曲 / 下一曲 | |
| `F11` | 进入 / 退出满屏歌词 | |
| `F12` | 显示 / 隐藏桌面歌词 | 与顶栏 T 按钮、托盘菜单同步 |
| `Esc` | 退出满屏歌词 / 关闭弹窗 | |

原有窗口内部快捷键完全保留，另加 `F12` 开关桌面歌词。

### 全局快捷键（系统级，窗口最小化 / 隐藏到托盘也生效）

在**设置弹窗 → 全局快捷键**中可自定义 5 项：**播放 / 暂停**（默认 `Ctrl+Alt+Space`）、**显示/隐藏桌面歌词**（默认 `Ctrl+Alt+L`，与顶栏 T 按钮同一开关）、**上一首**（默认 `Ctrl+Alt+←`）、**下一首**（默认 `Ctrl+Alt+→`）、**显示/隐藏面板**（默认 `Ctrl+Alt+M`，隐藏/最小化时唤出并聚焦主窗口，可见时隐藏到托盘）。支持数字小键盘键：`Num0`–`Num9`、`NumAdd`（+）、`NumSub`（-）、`NumMul`（*）、`NumDiv`（/）、`NumDot`（.），需开启 NumLock（未开启时小键盘发送方向键/导航键码）。
- 点击对应按钮后**直接按下新组合键**录入；`Esc` 取消录入，`Backspace` / `Delete` 清除绑定（也可点右侧 × 清除）；支持“恢复默认快捷键”。
- 为避免打字误触发，字母/数字类组合键须带 `Ctrl` 或 `Alt`（可再加 `Shift`），`F1`–`F12` 可单独绑定；录入与别的项重复的组合键会被拒绝并提示。
- 绑定实时写入 `config.json` 并立即调用 `RegisterHotKey` 生效；组合键被其他软件占用导致注册失败时会弹出提示，可在设置里更换。
- 显示 / 隐藏歌词这一项切换的是 `desktop_lyrics` 总开关（与顶栏 T 按钮、托盘「桌面歌词」一致），开启后是否因暂停隐藏仍由「暂停隐藏」决定。
- 进入录制状态时**会临时注销全部全局快捷键**（防止按 `Ctrl+Alt+L` 等已有绑定时误触发开关歌词 / 切歌），录制完成、取消或关闭设置弹窗后自动按最新配置恢复注册。
- **系统媒体键**：设置里勾选「响应系统媒体键」（`media_keys`，默认开启）后，键盘/耳机上的播放/暂停、上一首、下一首会通过 Windows 系统媒体控制（SMTC）生效，最小化到托盘也有效；关闭该开关后媒体键交给其他播放器。不写入系统「正在播放」元数据。

桌面歌词窗口：歌词本身**不响应双击 / 右键**（不会触发播放控制或菜单）。**未锁定**时按住歌词文字笔画可拖动换位（位置自动记忆并立即写入 `config.json`；分层窗口透明缝隙处点击天然穿透到桌面）；**锁定**后整窗鼠标穿透，可透过歌词直接操作下层窗口。显示 / 隐藏与锁定 / 解锁统一在**主窗口顶栏**（T 图标、锁图标按钮）或**托盘右键菜单**（“桌面歌词”“锁定桌面歌词（点击穿透）”两个勾选菜单项）或设置弹窗中切换；排版（双行 / 单行 / 单行两列）、字号、加粗、配色、描边开关、描边色与列间距滑块均在**设置弹窗 → 桌面歌词**中即时生效。

## 配置与数据

DMusic 采用便携设计，全部数据保存在程序同目录的 `data\` 中；首次加载会把旧版散落在 exe 同级的 `config.json` / `cache.json` / `cache\` / `update\` 自动迁移进来：

| 路径 | 说明 |
| :--- | :--- |
| `data\config.json` | 应用设置（音源、音量、桌面歌词、热键、代理等） |
| `data\list.json` | 播放数据（播放列表、当前播放歌曲、播放模式、自定义歌单与当前选中歌单），与设置分离；临时文件 + rename 原子写入 |
| `data\cache.json` | 元数据 / 歌词缓存 |
| `data\logs\dmusic.log` | 运行日志（2MB 轮转） |
| `data\cache\` | WebDAV 曲目下载缓存（LRU 清理，上限 3GB） |
| `data\lyrics\` | WebDAV 曲目歌词缓存（`<track_id>.lrc`） |
| `data\update\` | 升级暂存目录、下载包与 `apply_update.ps1` |

`data\config.json` 结构（首次启动自动生成，也可手动修改）：

```json
{
  "roots": ["D:\\Music"],
  "webdav": [],
  "volume": 0.8,
  "lyrics_online": false,
  "close_to_tray": true,
  "update_mirror": "https://x.199311.xyz/",
  "lyric_search_proxy": "http://127.0.0.1:10809",
  "lyric_font_size": 48.0,
  "mid_lyric_font_size": 13.0,
  "desktop_lyrics": false,
  "dl_locked": false,
  "dl_font_size": 34.0,
  "dl_scheme": 0,
  "dl_bold": false,
  "dl_mode": 0,
  "dl_outline": true,
  "dl_outline_scheme": 0,
  "dl_col_gap": 48,
  "dl_hide_on_pause": false,
  "lyric_t2s": true,
  "lyric_click_seek": true,
  "lyric_auto_scroll": true,
  "dl_x": -1,
  "dl_y": -1,
  "hk_play_pause": "Ctrl+Alt+Space",
  "hk_desk_lyrics": "Ctrl+Alt+L",
  "hk_prev": "Ctrl+Alt+Left",
  "hk_next": "Ctrl+Alt+Right",
  "hk_panel": "Ctrl+Alt+M",
  "media_keys": true,
  "last_pick_dir": ""
}
```

`data\list.json` 结构（只有播放列表 / 当前歌曲 / 播放模式变化时才写它，不再连带重写 `config.json`）：

```json
{
  "playlist": [
    { "source": "local:D://Music", "path": "D://Music//周杰伦 - 七里香.flac" }
  ],
  "current": { "source": "local:D://Music", "path": "D://Music//周杰伦 - 七里香.flac" },
  "play_mode": "list_loop",
  "position": 83.4,
  "playlists": [
    { "name": "通勤", "tracks": [ { "source": "local:D://Music", "path": "D://Music//周杰伦 - 七里香.flac" } ] }
  ],
  "active_playlist": "通勤"
}
```

- **旧配置迁移**：旧版 `config.json` 里的 `playlist` / `play_mode` 首次启动时自动迁入 `data\list.json`，随后重写 `config.json` 删除这两个旧字段，保持单一数据源；`current` 启动后恢复为暂停态（不自动播放，点播放即接上；WebDAV 曲目未缓存时点播放会重新下载）；`position` 为当前歌曲播放进度（秒），播放中每 5 秒、暂停/退出时写入 `list.json`，启动恢复时续播到该位置（超出时长则从头）；切歌/重播/播完/移出列表会归零。
- **歌单**：`playlists` 保存用户自定义歌单（`name` + `tracks` 原始条目），`active_playlist` 为当前选中歌单名，空字符串表示内置「全部」；旧版 `list.json` 没有这两个字段时自动按空处理。加载时自动清洗：名称去空白并截到 10 字、跳过空名 / 「全部」/ 重名、剔除空路径条目，失效的 `active_playlist` 回退为「全部」。
- **音源**：`roots` 为本地文件夹列表，`webdav` 为 WebDAV 库（地址 / 账号 / 密码，配置文件中明文保存）；`last_pick_dir` 记住上次选择文件夹时所在的目录。
- **歌词搜索代理**：`lyric_search_proxy` 默认 `http://127.0.0.1:10809`，留空表示直连。
- **主题**：`theme` 为主窗口主题，`"dark"`（默认）或 `"light"`（白色主题）；旧配置没有该字段时按 `"dark"` 加载。
- **播放列表 sheet 与歌曲详情**：原常驻右侧栏（播放列表 + 封面歌曲信息）已整体移除，主界面不再展示封面 / 歌名 / 歌手（封面位图解码与缓存、顶栏 `PanelRight` 按钮及 `config.json` 的 `show_right_panel` 字段一并删除，旧配置里的该字段读入时忽略）。播放队列改由中栏控制栏按钮行最右侧的列表图标按钮打开，使用 cpui `sheet`（`side(Side::Right)`、宽 384）从窗口右侧滑出，带遮罩且为模态，Esc / 点击遮罩 / 头部「收起播放列表」按钮关闭；sheet 头部保留队列来源与首数、定位正在播放、清空播放列表，列表行保持单击不播、500ms 内双击播放，行尾「⋯」菜单可加歌单 / 从播放列表移除。控制栏底行固定显示 `音质 · 大小 · 来源 · 文件名`（缺项省略），远程曲目缓冲时改为强调色「正在缓冲 xx% · 已下载 / 总大小」；左栏歌曲行的格式徽标悬停显示文件大小 tooltip。共享歌曲菜单新增「歌曲详情」与本地曲目专属「编辑歌曲信息」；详情弹窗分组只读展示——基本信息（标题 / 歌手 / 专辑 / 时长 / 格式 / 音质）、音频参数（编码与文件类型 / 位深 / 采样率 / 比特率 / 声道 / 文件时长，本地曲目打开时用 lofty 现场读文件头，WebDAV 曲目仅提示未读取）、文件与来源（文件大小 MB 与精确字节 / 文件名 / 所在目录 / 路径 / 数据源 / 歌词来源 / 内嵌封面），所有值可拖选复制（cpui `Text::selectable`）。
- **桌面歌词**：`desktop_lyrics` 开关；`dl_locked` 鼠标穿透；`dl_font_size` 字号（逻辑 px）；`dl_bold` 加粗（默认 `false`）；`dl_mode` 排版（`0` 双行 / `1` 单行 / `2` 单行两列）；`dl_scheme` 配色方案索引（网易红 `#FC3B5B` / 天际蓝 / 活力紫 / 清新绿 `#31C27C` / 暖阳橙）；`dl_outline` 描边开关；`dl_outline_scheme` 描边配色索引（`0` 柔和灰 / `1` 浅灰光 / `2` 深黑影 / `3` 白色光）；`dl_col_gap` 单行两列间距（逻辑 px，默认 `48`，范围 `0–240`）；`dl_hide_on_pause` 暂停时隐藏桌面歌词窗口（默认 `false`，暂停本身不调暗变色）；`dl_x` / `dl_y` 窗口位置（逻辑像素，`-1` 自动放在工作区底部居中）。
- **繁转简**：`lyric_t2s` 控制歌词搜索保存时是否将繁体转简体（默认 `true`，对应弹窗「繁转简」勾选框）。
- **歌词交互开关**：`lyric_click_seek` 是否允许点击歌词行跳转（默认 `true`），`lyric_auto_scroll` 是否自动滚动跟随当前行（默认 `true`）；主窗口歌词头右侧与满屏歌词顶栏左侧各有两个图标开关（开启高亮、关闭灰色），改动即时写入 `config.json`；关闭自动滚动后滚轮可自由滚动，不再被拉回当前行。
- **实时频谱**：`visualizer_show`（默认 `false`，即默认关闭）控制主窗口与满屏歌词中「歌词区底部、进度条上方」频谱带显隐（两处歌词头各有图标开关，即时写入 `config.json`）；`visualizer_style` 选样式（`rainbow_bars` 彩虹分段柱 / `accent_bars` 主题色圆角柱 / `gradient_bars` 暖色渐变柱 / `pill_gradient` 渐变胶囊柱 / `wave` 波浪曲线）；设置弹窗「频谱样式」下拉第一项为「关闭」（等价于 `visualizer_show = false`），选择其余样式则自动开启。频谱带宽度与进度条轨道严格等宽（主窗口左右各让出 46px 时间标签 + 10px 间距，满屏在 860px 进度条行内左右各让出 50px + 12px），柱子按画布宽度铺满。频谱由 WASAPI 环回采集默认播放设备混音（跨迭代累积样本凑满 2048 点窗口）+ 2048 点 FFT 得出，每频段做自适应增益（AGC，按当前电平相对自身慢平均功率的偏离映射高度，稳态落在低位、瞬态冲高，避免固定刻度下长期贴顶）；包络上升约 50ms、回落约 115ms（对齐参考视觉节奏），播放中每根柱子至少保留 1 格、不留空档，停播后衰减归零、完全无格；仅在 DMusic 播放时启用，暂停时平滑落回基线；桌面歌词不显示。
- **主界面歌词字号**：`mid_lyric_font_size` 控制中栏歌词基准字号（默认 `13`，范围 `10–40`，非当前行 = 基准字号，当前行 = 基准字号 + 3 并加粗，行高按 `字号 × 2.2 + 8` 同步缩放）；中栏歌词头「歌词」右侧有 `−` / `+` 两个按钮调节并即时写入 `config.json`，调整后自动把当前行重新对齐回居中。
- **全局快捷键**：`hk_play_pause`（播放/暂停）、`hk_desk_lyrics`（显示/隐藏桌面歌词）、`hk_prev`（上一首）、`hk_next`（下一首）、`hk_panel`（显示/隐藏面板），字符串如 `"Ctrl+Alt+Space"`（支持 `Ctrl`/`Alt`/`Shift` 组合、`F1`–`F12` 与数字小键盘 `Num0`–`Num9`/`NumAdd`/`NumSub`/`NumMul`/`NumDiv`/`NumDot`）；`""` 表示禁用该项；加载时自动规范化并去重（同一组合键只保留首个绑定）。
- **系统媒体键**：`media_keys`（默认 `true`）控制是否通过 Windows SMTC 响应系统媒体键（播放/暂停、上一首、下一首）；设为 `false` 时关闭本程序的 SMTC 命令管理器，把媒体键让给其他播放器。
- **桌面歌词字号一致性**：双行与单行两列的两行/两列始终共用同一个计算后的字号（按最宽行或两列总宽统一缩字号），不会再出现一边大一边小。

## 自己编译

需要 Rust toolchain（详见 [Cargo.toml](Cargo.toml)，rust-version ≥ 1.89）。

```powershell
# Windows 本机构建脚本（交互菜单或直接传参）
.\build.bat        # 交互选择：0=调试运行，1=Release，2=打包 Zip，3=测试
.\build.bat 1      # 构建 dist\DMusic.exe
.\build.bat 2      # 构建并打包 dist\DMusic.<version>.win_x64.zip + dist\latest.json
cargo test         # 运行单元测试
```

脚本自动探测 `D:\rust\.cargo|.rustup` 或 `M:\rust\.cargo|.rustup`；发布时推送 tag（如 `v0.3.0`）触发 [.github/workflows/release.yml](.github/workflows/release.yml) 构建上传。

## 目录结构

```text
DMusic/
├── Cargo.toml / build.rs / build.bat
├── icons/                      应用图标（app-icon.png 运行时窗口图标、app.ico 嵌入 exe）
├── .github/workflows/          release.yml：tag / release 触发构建发布
└── src/
    ├── main.rs                 入口：单实例、日志初始化、panic 钩子、cpui 启动
    ├── lib.rs                  模块声明
    ├── app.rs                  主状态机与界面（列表、播放栏、歌词、设置与歌词搜索弹窗）
    ├── config.rs               data/ 目录布局、config.json / list.json 持久化、旧数据迁移
    ├── library.rs              曲库扫描、元数据与歌词缓存
    ├── player.rs               Media Foundation 播放引擎线程
    ├── lyrics.rs               .lrc 解析与同步
    ├── lrclib.rs               lrclib.net 搜索、排序、繁转简与歌词保存
    ├── desklyrics.rs           桌面歌词：cpui 第二窗口（固定尺寸透明置顶）+ 统一字号多排版描边渲染 + 位置记忆
    ├── hotkeys.rs              全局快捷键组合键模型、cpui Shortcut / 字符串转换与 Win32 VK 映射
    ├── webdav.rs               WebDAV PROPFIND 扫描、下载缓存
    ├── updater.rs              在线升级：检查 / 下载 / 解压 / PowerShell 覆盖重启
    ├── log.rs                  data/logs 日志与轮转
    └── win.rs                  Win32：托盘、单实例、无边框守卫、桌面歌词维护、RegisterHotKey 全局热键
```

## 踩坑记录

- **黑框 cmd 窗口**：入口加 `#![cfg_attr(windows, windows_subsystem = "windows")]`。
- **窗口圆角是「美化陷阱」**：曾用 DWM（Win11）/ `CreateRoundRectRgn` + `SetWindowRgn`（Win10）做四周圆角，但 Win10 的窗口区域方案与远程会话动态分辨率叠加后观感很差（锯齿、边缘白线），已整体移除——只保留无边框窗口 + 每帧 `ensure_borderless_frame` 守卫。
- **ureq 3 发不出 PROPFIND**：协议层硬编码标准方法白名单（`MethodVersionMismatch`），WebDAV 改为手写 HTTP/1.1 客户端（`TcpStream` + `native-tls`，支持 chunked / 重定向）。
- **HTTP 流 FLAC seek 报 `DecodingError(3)`**：Media Foundation 限制，直连/代理均复现；规避为先下载到 `data\cache` 再本地播放。
- **`M://rust//...` 混合分隔符路径播放失败**：`StorageFile::GetFileFromPathAsync` 报 `0x80070057`，统一走 `config::normalize_local_path` 规范化。
- **ureq 3 + native-tls HTTPS 失败**：默认 `RootCerts::WebPki` 触发 schannel `unable to find any user-specified roots in the final cert chain`；显式设置 `.root_certs(PlatformVerifier)` 用系统证书库。
- **代理地址要带 scheme**：`ureq::Proxy::new("127.0.0.1:10809")` 解析失败，先补 `http://`；留空则直连。
- **手写图标资源**：ICO 字节序错误会让 windres 报 `does not contain icon data`；`build.rs` 按 TARGET 判断平台，优先 `windres` / `llvm-rc`，缺失时退回纯 Rust 生成 COFF `.rsrc`。
- **暂停后恢复界面冻结**：引擎线程不唤醒 UI 且 `poll` 只在帧初调度重绘；`player.rs` 加 `set_waker` + 状态变化 `signal()`，帧末兜底重绘。
- **关窗口进程不退出**：自定义 `update` 覆盖默认退出逻辑，改为 `allow_quit || windows().is_empty()` 时退出。
- **满屏/托盘「上一曲」超过 3 秒重播当前曲**：新增 `prev_track_switch` 绕过 3 秒回退判断，保留底部按钮原行为。
- **快捷键被抢**：`ui.take_key` 前需判断弹窗是否打开（`is_dialog_open`）与搜索框焦点（`Response::focused()`）；弹窗内回车用 `Response::submitted()`。
- **升级覆盖不了运行中的 exe**：解压到 `data\update\staging` → 写 `apply_update.ps1` → 退出自身 → 脚本等进程退出后覆盖重启（失败重试）；包内自带的 `data\config.json` / `data\cache.json` 必须先删除以免覆盖用户配置。
- **windows-sys 类型位置**：`SYSTEMTIME` 在 `Win32::Foundation`，`GetLocalTime` 在 `Win32::System::SystemInformation`；`ClientToScreen` 在 `Win32::Graphics::Gdi` 而不是 `WindowsAndMessaging`。
- **远程会话动态分辨率下的边框复活**：cpui 的无边框依赖 `WM_NCCALCSIZE` 子类把客户区扩满窗口；远程桌面改分辨率 / DPI 变化后，系统可能重新把原生标题栏画出来（白边 + 系统按钮压在自绘标题栏上）。应用在 `App::ui` 里节流用 `win::ensure_borderless_frame(hwnd)`（句柄由 `ui.window_handle()` 直接提供，不走 `EnumWindows`）检测「客户区顶部偏移 > 0」（仅普通窗口化状态，最大化/满屏/最小化跳过），发现后先确保 `WS_THICKFRAME` 在位，再 `SetWindowPos(SWP_FRAMECHANGED)` 强制重算；仍失败则去掉 `WS_CAPTION` 兜底。
- **lrclib 细节**：先按 `artist_name` + `track_name` 查、空结果回退 `?q=`；UA 带 `DMusic/<ver> (https://github.com/dhjz/dmusic)`；`instrumental` 或无歌词记录跳过；超时连接 15s / 总 45s，失败原因回显到弹窗。
- **桌面歌词：直接用 cpui 第二窗口，别手搓 Win32**：cpui 0.5.0 的 `Options` 原生支持 `transparent` / `always_on_top` / `click_through` / `decorations(false)` / `skip_taskbar` / `focused(false)`，运行时在 `Ui` 上有 `drag_window`（原生拖动）、`set_click_through`（锁定穿透）、`set_window_position`、`window_position`、`window_monitor().work_area`——第一版手写的 GDI+ 分层窗口线程（GdiplusStartup、PARGB 位图 `GdipCreateBitmapFromScan0` 返回 InvalidParameter、UpdateLayeredWindow、独立消息循环、跨线程共享状态约 600 行 FFI）整体删掉，换成一个 `Window::named("desk-lyrics")` 的普通 cpui 窗口 + `ui.canvas(...).paint(|p| ...)` 描边文字（多层 1px 偏移文字模拟描边），同步/拖动/穿透全部走现成 API。
- **cpui 透明窗口的坑**：`GdipCreateBitmapFromScan0` 不支持 `PixelFormat32bppPARGB`（返回 status=2，用 ARGB）；透明窗口是 per-pixel alpha 命中——只有文字笔画可点，字与字缝隙点击会穿透到桌面（网易云同样行为）；`ui.window_size()` / `set_window_size` 管的是内容逻辑尺寸，Win32 `GetClientRect` 还包含 cpui 自加的阴影边距，不要拿两者互相对账；RDP 动态分辨率 / DPI 变化期间 `set_window_position` 与 `window_position` 的单位可能短暂不一致，不要每帧把读回的位置回设（会震荡），位置只在打开时设置 + 变化时通过 `Moved` 事件持久化自纠偏；`update()` 在 waker 唤醒时运行，配置开关桌面歌词后要主动 `wake()` 才会开窗；暂停时应保持当前行（`index_at` 的条件不能只限播放中），否则暂停时歌词会整条消失；不要擅自给暂停状态加变灰/调暗（用户明确不要）；没点歌时直接关闭桌面歌词窗口，不要画“空透明 canvas”糊弄。
- **桌面歌词位置每次重启/重开都在变、config.json 里坐标对不上（多层原因叠加）**：1）拖动去抖用了“距上次上报 ≥400ms 才报”但**被拒的位置不再补报也不排后续重绘**，鼠标松开后的最后一段位移直接丢在内存外，`dl_x/dl_y` 只存了拖动途中的中间坐标；2）`cfg_dirty` 只在主窗口 `poll()` 里落盘——主窗口暂停或隐藏到托盘时 `poll` 不跑，拖完根本不写 `config.json`；3）`update()` 开窗宽度硬编码按屏幕宽 `1600` 算，而 `desk_ui` 用真实 `work_area` 宽算，首帧尺寸不一致又触发 `set_window_size`，左上角不动宽度突变导致文字视觉位置跳动；4）真正越界的脏数据（如 `dl_x=1800, dl_y=1200` 超出 125% 缩放下逻辑工作区 `2048×1112`）直接传给 `Options.position`，`desk_ui` 首帧用 `ui.window_monitor()` 拿工作区做修正，但窗口完全在屏幕外时 winit `current_monitor()` 为 `None`（`window_monitor()` 也是 `None`），修正逻辑被跳过、窗口永远卡在屏幕外。修法：目标宽度只由模式/字号/列间距决定（开窗与窗内算出的宽度一致）；尺寸变化按中心不动调整；位置跟踪在拖动停稳约 90ms（或鼠标松开）后立即上报并当场 `save_cfg()` 写盘；工作区获取在 `window_monitor()` 为 `None` 时回退 `ui.monitors()` 主屏，首帧强制把位置夹进工作区；两列/双行字号取共享字号（按总宽统一缩放），不再各自缩导致一行大一行小。
- **全局快捷键实现要点**：cpui 自身不管系统全局热键，Win32 用 `RegisterHotKey`（务必加 `MOD_NOREPEAT`，否则按住热键会连发 toggle 导致播放/暂停疯狂抖动）；热键注册以托盘隐藏窗口句柄 `hwnd` 为宿主，其所属托盘线程的 `GetMessageW` 消息循环里直接拦截 `WM_HOTKEY` 处理并 `continue`（同时 `tray_wndproc` 兜底分支），映射到现有 `TrayEvent`（`PlayPause` / `DesktopLyrics` / `Prev` / `Next`）经 `channel + waker.wake()` 交给界面线程执行——不用新开热键线程。同时 `take_key` 消费掉命名键，避免录制 Space/F11/Esc 时误触发窗口内播放、满屏或关掉设置弹窗。
- **`RegisterHotKey` 必须在宿主 `hwnd` 属主线程调用**：从主 UI 线程拿托盘线程的 `hwnd` 直接 `RegisterHotKey` 会 4 项全部返回 0（`failed=[0,1,2,3]`）。正确做法是主线程把参数放进互斥队列后 `SendMessageTimeoutW(tray_hwnd, WM_HOTKEYS_SYNC, ..., SMTO_ABORTIFHUNG, 2000)`，在 `tray_wndproc`（托盘线程上下文）里执行 `UnregisterHotKey`/`RegisterHotKey` 并通过 `LRESULT` 位掩码返回失败项。默认播放/暂停原为 `Ctrl+Alt+P`，实测被本机其他软件占用（只有该项注册失败），改为空闲的 `Ctrl+Alt+Space`（「恢复默认快捷键」按钮与 tooltip 要同步改，否则会把坏默认值写回去）。
- **录入 `Ctrl+Alt+字母` 时 cpui `ui.input().shortcuts` 完全收不到**：Windows 上 `Ctrl+Alt` 等价于 AltGr，tao/winit 生成的事件 `logical_key` 不是普通 `Character`（而是带控制码/`Unidentified`），cpui `view.key` 因此不调用 `push_shortcut`——实测 `Ctrl+P`/`Ctrl+Shift+K`/`Alt+F9`/`F8` 都能进 `shortcuts`，唯独 `Ctrl+Alt+K`/`Ctrl+Alt+M` 一个事件都没有。修法：Windows 录制态改用 `GetAsyncKeyState` 对候选非修饰键做**物理按下边沿检测**（修饰键状态实时读 `VK_CONTROL`/`VK_MENU`/`VK_SHIFT`，20ms 重绘轮询保证不漏短按），Esc 取消、Backspace/Delete 清除；非 Windows 保留 `shortcuts` 分支。
- **桌面歌词锁定/解锁或显隐后变纯黑底（cpui 0.5.0 自身的坑）**：`platform::set_click_through` 在 Windows 调用 winit `set_cursor_hittest`，winit 重写整份 `GWL_EXSTYLE` 会删掉 `WS_EX_LAYERED`；而 cpui `view.set_click_through` 里 `if platform::set_click_through(...) { invalidate; redraw }` 因该函数固定返回 `false` 而不触发重绘，窗口就停在纯黑 GDI 底。规避：1）不需要展示时直接 `close_window`（没点歌/满屏歌词/暂停隐藏），连窗口都不存在；2）`desk_options` 初始非穿透，新窗口首帧非必要时不下发 `set_click_through(false)`；3）配置/锁定变化处主动 `ui_waker.wake()`（`Event::Wake` 在 runner 里会 `update` + `redraw_all`，且每帧末尾 `renderer.window_changed()` 会 `Layered::restore` 补回 `WS_EX_LAYERED` 并 `UpdateLayeredWindow`）；4）绝不用外部 Win32 `SetWindowPos` 移动 `UpdateLayeredWindow` 窗口后不做重绘，外部移动后分层表面可能清空成黑底。
- **cpui 透明歌词窗「纯黑块 + 卡死」根因**：cpui 0.5.0 Windows 透明呈现走 `UpdateLayeredWindow`（`Layered`），提交时若 `GetWindowRect` 与后备位图尺寸不完全相等会**直接丢弃位图提交**，分层窗口只剩黑底——而歌词每句宽度都不同，若随文字动态 `set_window_size` 就会频繁触发尺寸不一致（叠加 125% DPI 舍入误差），表现为间歇纯黑块和视觉卡死。同时每帧 `set_click_through` / `set_window_position` 会触发自激消息循环。正确做法：**窗口尺寸固定**（只随排版模式 / 字号 / 屏幕宽度变化，超宽文字缩字号适配而不改窗口），`set_click_through` 只在状态变化时调用，位置只首次摆放一次 + 防抖持久化。
- **歌词窗仍出现在 Alt+Tab / 被覆盖 / 样式被 winit 冲掉**：winit 0.30 的 `skip_taskbar(true)` 只调 `ITaskbarList::DeleteTab`（隐藏任务栏按钮），内部 `ON_TASKBAR` 标志仍为 `true`；而无 owner 窗口 `to_window_styles()` 恒带 `WS_EX_APPWINDOW`。更隐蔽的是 `set_click_through` 底层 `set_cursor_hittest` 在**帧构建末尾**调用 `WindowState::set_window_flags` 按缓存 flags **全量重写 `GWL_EXSTYLE`**，把手动 `SetWindowLongW` 加上的 `WS_EX_TOOLWINDOW` 抹掉、补回 `WS_EX_APPWINDOW`（表现为刚修好的样式一切换穿透就又进 Alt+Tab）。解法是：在 `desk_ui` 里用 `ui.window_handle()` 取**精确原生 HWND**（不要靠标题 `EnumWindows` + 350ms 节流，启动早期窗口未显示或刚被重写时会漏修），加 `WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE`、去 `WS_EX_APPWINDOW`（保留 `WS_EX_LAYERED` / `WS_EX_TRANSPARENT`），并在 `desk_frame` 与 `App::update` 中**每次检查、发现不对立即修**（置顶断言单独按 1s 节流，不移动不激活），同时用 `SetWindowPos(HWND_TOPMOST)` 保持置顶，从而不进 Alt+Tab、不被普通窗口盖住、点击也不抢焦点。
- **`EnumWindows` + `GetWindowTextW` 把主 UI 线程永久卡死（全局热键偶发不响应的真正元凶）**：无边框守卫 `ensure_borderless_frame` 原先放在主窗口 `App::ui` 里，每帧用 `EnumWindows` 按标题 `"DMusic"` 找主窗口，`enum_proc` 里调 `GetWindowTextLengthW` / `GetWindowTextW`——这两个 API 对**非本线程窗口**会同步 `SendMessage(WM_GETTEXT*)`（即使窗口属于同一 PID 的另一线程，如桌面歌词窗口线程，或跨线程瞬时无响应的窗口都会阻塞）。主线程一旦卡在 `App::ui` 里出不来，winit 回调期间 `event_handler` 处于 `take()` 状态，所有后续 `Event::Wake`（全局热键、托盘、唤醒消息）全被缓冲进 `event_buffer` 不再派发——现象就是「托盘线程明明收到 WM_HOTKEY 并入队成功、`w.wake()` 也调了，但 `App::update` 再也不消费，连 `WM_NULL`/`PrintWindow` 却都正常」。修法：主窗口句柄在 `App::ui` 直接用 `ui.window_handle()`（`RawWindowHandle::Win32`）取精确 HWND 传给 `ensure_borderless_frame(hwnd)`，彻底删掉 `EnumWindows` 遍历并加 500ms 节流。排障方法：GNU 工具链没有 `.pdb`（DWARF 内嵌 exe），用 `SuspendThread` + `GetThreadContext` + `StackWalk64` 抓**主窗口所属线程**（`GetWindowThreadProcessId` 取主 TID，别取最小 TID 的工作线程）的栈地址，再用 `addr2line.exe -f -C -e target/debug/DMusic.exe <0x140000000 + RVA>` 即可直接还原出 `App::ui → ensure_borderless_frame → enum_proc (win.rs:432)` 的精确源码行。
- **锁定桌面歌词后窗口位置“飘”**：锁定原先走 `ui.set_click_through(true)` → cpui/winit `set_cursor_hittest` → `WindowState::apply_diff` 按缓存 flags 重写整份 `GWL_STYLE`/`GWL_EXSTYLE`（补回 `WS_CAPTION|WS_BORDER`）并 `SetWindowPos(SWP_FRAMECHANGED)` 重算非客户区，无边框窗口客户区/位置随之偏移。修法：穿透切换不用 cpui API，改由 `win::set_desk_click_through(hwnd, locked)` 直接 `GetWindowLongW/SetWindowLongW(GWL_EXSTYLE)` 增删 `WS_EX_TRANSPARENT`（命中测试位无需 `SWP_FRAMECHANGED`）；`maintain_desk_window` 每次按 `DESK_LYRICS_LOCKED` 兜底同步，且只在工具窗口/不激活等框架位变化时才调用 `SWP_FRAMECHANGED`。
- **小键盘键码缺失**：`hotkeys.rs` 候选键表原本只有主键盘区，`GetAsyncKeyState` 轮询永远抓不到 `VK_NUMPAD0..9`（`0x60–0x69`）与 `VK_MULTIPLY/ADD/SUBTRACT/DECIMAL/DIVIDE`（`0x6A/0x6B/0x6D/0x6E/0x6F`，`0x6C` 为 `VK_SEPARATOR`）；已加入候选表与名称映射（`Num0`…`Num9`/`NumAdd`/`NumSub`/`NumMul`/`NumDiv`/`NumDot`，解析兼容 `num+` 等别名）。注意小键盘关 NumLock 时发出的是方向/Home/End 键码，需开启 NumLock。另外不要把 `+` 直接拼进显示名（`Ctrl+Alt+Num+` 会被 `parse_plus` 的 `+` 分隔拆坏），所以 `+` 用 `NumAdd` 等语义名。
- **歌曲标签 `kuwo` 等脏值**：下载器常把标签 `title`/`artist` 都写成来源名，原逻辑只要有标签就采信。现在 `sanitize_meta_names` 对标签做校验（来源名、未知、网址、纯符号/数字、标题与歌手完全相同等）并回退 `split_name(文件名, 目录名)`，读历史缓存时也跑一次。**编辑原信息**直接用已有 `lofty`：`TaggedFileExt::insert_tag(Tag::new(primary_tag_type))` 补建缺失标签 → `Accessor::set_title/set_artist/set_album` → `AudioFile::save_to_path(path, WriteOptions::default())`，无需新增依赖；写回后更新内存 `Track` 的标题/歌手/专辑/大小/时长，文件 mtime 变化会让下次扫描自动重解析缓存；播放中文件被占用时写回失败会显示错误提示。
- **播放数据拆出 `list.json`**：`playlist` / `play_mode` 原先塞在 `config.json`，拖音量、拖桌面歌词等高频写配置都会重写整个列表，且一处损坏设置和列表全丢。现在 `AppConfig` 只剩设置，新增 `PlaylistFile { playlist, current, play_mode }` 存 `data/list.json`，`persist_playlist` / `sync_list_current` / `set_play_mode` 只写它；`config::load()` 首次发现没有 `list.json` 且旧 `config.json` 含这两个字段时迁移并重写 `config.json`（旧文件用 `serde_json::Value` 取字段，`AppConfig` 删字段后忽略未知字段）；`write_atomic` 用 `with_extension("json.tmp")` + rename；升级保留列表 `PRESERVED` 必须加 `data/list.json`，否则更新会丢掉用户歌单；启动恢复当前歌曲给播放器加了 `Cmd::LoadPaused`（`SetSource` 后不 `Play`、状态置 `ST_PAUSED`），`toggle_play` 对未打开状态回退 `start_track(current)`，避免恢复的 WebDAV 曲目未缓存时点播放没反应。
- **「打开目录」跑到「文档」**：`explorer.exe /select,<路径>` 用 `Command::arg` 传整个 `/select,路径` 时，Rust 遇含空格路径会给整个参数再包一层引号（`"/select,M://a b\c.mp3"`），explorer 解析失败就打开默认「文档」目录。改用 `std::os::windows::process::CommandExt::raw_arg` 自己拼 `/select,"<路径>"`。
- **桌面歌词重启位置老是变**：工作区 clamp 上限 `max_y = work_area.h - 窗口高 - 4`（本机 125% 缩放下正好 1074），而手动拖动不做 clamp，用户把歌词拖到任务栏附近更低处时保存的是真实坐标；下次重启/重新打开窗口（暂停隐藏后恢复、切满屏等）首帧按工作区 clamp 把窗口拉回 1074，并且首帧无条件 `push(DeskAction::Moved)` + 主循环无条件 `save_cfg()` 把 clamp 后的值写回配置，原位置就丢了。修法：位置边界统一改用整块屏幕 `Monitor.bounds`（拖动、恢复、尺寸变化重算中心都用同一个边界，允许压到任务栏区域），拖动时同步 clamp 保证「看到的就是保存的」；首帧原样恢复已有坐标不再上报 `Moved`（仅自动摆放或坐标被修正时才上报）；主循环只在 `dl_x/dl_y` 真的变化时 `save_cfg()`。
- **主界面（中栏）歌词字号与滚动居中**：中栏歌词原先行高固定 `36`、当前行不设 `text_size`（继承正文），非当前行固定 `13`。改为 `mid_lyric_font_size`（默认 13，10–40）控制非当前行字号，当前行 `字号 + 3` 加粗，行高 `字号 × 2.2 + 8`；`lyric_pad_h` 由 `(viewport - row_h) / 2` 每帧重算，字号变化时 `pad_changed` 会触发重新对齐，并显式把 `lyric_scroll_to` 设为当前行、清掉手动滚动暂停，避免调字号后当前行偏离中心。字号按钮放在歌词头「歌词」右侧（`IconName::Minus/Plus` icon-only 按钮，必须带 `.tooltip()`），改动只标 `cfg_dirty` 由 800ms 防抖写 `config.json`。
- **启动恢复当前歌曲没恢复播放进度**：`Cmd::LoadPaused` 只 `SetSource` + `Pause`，`pos_ms` 从 0 开始；且媒体刚 `SetSource` 时 `NaturalDuration` 还是 0，立即 `SetPosition` 会被 Media Foundation 忽略。修法：`PlaylistFile` 新增 `position`（秒），播放中每 5 秒、`cfg_save_now()`（暂停/退出/关闭窗口）时写 `list.json`（仅当状态为 PLAYING/PAUSED/OPENING 且变化 >0.05 秒，避免启动恢复态反复写盘），切歌/移出列表/播完归零；`LoadPaused(target, position)` 把 `pending_restore` 交给引擎，先把 `pos_ms` 设为恢复值让界面立刻显示上次进度，引擎 tick 在 `NaturalDuration > 0` 后才真正 `SetPosition` 并在该轮 `break 'tick` 跳过位置写回（否则会被旧的 0 覆盖），用户点播放时也会先尝试设一次。恢复位置超出当前时长（文件被替换）则从头开始。
- **桌面歌词「启动跳一下 / 位置一格一格变」的真正根因**：把边界改成整屏后，用户把歌词拖到工作区外（例如 `dl_y=1114`，压住任务栏区域）能保存、当次拖动时窗口也能停在那里；但**下次启动时系统在窗口首次 `ShowWindow` 时把窗口夹回工作区**（`1343+47=1390` 恰好贴工作区底，即逻辑 y 变成 1074），而 `desk_ui` 首帧以为窗口在 1114（`ui.window_position()` 返回创建时的位置）、显示后停稳检测看到的才是 1074，400ms 后把 1074 上报并写回 `config.json`，于是每次启动位置都掉 40 逻辑 px 且配置被改写。修法：`win::ensure_desk_placed(hwnd, dl_x, dl_y, scale)` 在窗口变为可见后按配置逻辑坐标 × 缩放用原生 `SetWindowPos(SWP_NOSIZE)` 强制摆回原位。后续补充：全屏自动隐藏后重开窗口时，系统夹取可能发生在首帧之后，旧版「首次位置匹配就停止纠偏」会提前收工，随后被动位置监听把被夹后的 1074 停稳上报写回配置 → 再次跳位。最终方案：1）`desklyrics` 不再监听/上报任何非主动的窗口位置变化——只有手动拖动（松手/拖动中）和改字号/排版后的主动居中重算才产生 `Moved`，系统夹取、重开等被动位移绝不写回 `config.json`（锁定后更是完全固定）；2）`ensure_desk_placed` 去掉首次匹配即停与 12 次上限：解锁时打开后 3 秒内持续核对纠偏（用户开始拖动立即 `cancel_desk_placement` 取消），锁定（`dl_locked`）时每帧持续强制对齐配置坐标；3）`desk_frame` 先处理本轮 `Moved` 更新配置再执行纠偏。注意判断 scale 用 `window_monitor().scale`（回退主屏）而不是写死 1.25。
- **重启后播放列表被清空（严重）**：`App::new()` 里 `self.playlist` 初始为空 `Vec::new()`，播放列表此时只存在 `self.list.playlist`（`list.json`）里，需要等扫描完成 `finish_scan()` 调 `resolve_playlist()` 才能按 `source+path` 映射成 track id。但 `start_scan()` 第一行调用了 `persist_playlist()`：它遍历空的 `self.playlist` 得到 `entries=[]`，与 `self.list.playlist` 不等 → 把 `self.list.playlist` 覆盖成空数组并 `save_list_data()` 写盘，**每次启动都把 `list.json` 里的歌单清空**（只剩启动后手动点播加入的曲目）。修法：删掉 `start_scan()` 里的 `persist_playlist()`；`finish_scan()` 的 `persist_playlist()` 也加 `if !self.library.is_empty()` 保护，避免曲库目录临时不可访问（扫描结果为空）时把歌单误清。原则：`persist_playlist()` 只能在 `self.playlist` 已完成本轮 `resolve_playlist()` 映射后调用，启动/重扫早期绝不能拿“尚未解析的空 id 列表”去反推并覆盖持久化歌单。
- **`icon_only()` 按钮必须同链式调用 `.tooltip()`**：cpui `button.rs` 有 `debug_assert!(!icon_only || ui.tooltip_pending, "an icon-only button needs a tooltip")`；`tooltip_pending` 由同一链式调用里的 `.tooltip(...)` 在 `place` 阶段置位。漏写时 debug 版直接 panic 中断当帧 `App::ui`（连带后续歌词帧也跑不到，排查时极具迷惑性）；release 不 panic 但缺悬停提示。
- **全屏自动隐藏桌面歌词（抄 QuickFile 悬浮球）**：桌面歌词开关开启时，托盘线程里 `SetWinEventHook` 监听前台切换 / 最小化 / 捕获事件并 `PostMessage` 到托盘隐藏窗口同步状态，另加 500ms `SetTimer` 兜底（无边框全屏切换常无窗口事件）；判定用 `SHQueryUserNotificationState == QUNS_RUNNING_D3D_FULL_SCREEN` 判独占全屏，再以前台窗口矩形覆盖桌面歌词所在显示器的 `rcMonitor` 判无边框全屏，排除桌面/任务栏类（`Progman`/`WorkerW`/`Shell_TrayWnd` 等）、本进程窗口和其他显示器全屏；另抄了 QuickFile 的 `BOTTOM_VOL_GAME_EXES`（`league of legends.exe`/`cs2.exe`/`dota2.exe`/`valorant-win64-shipping.exe`/`overwatch.exe`/`tslgame.exe`/`genshinimpact.exe`/`yuanshen.exe`）按前台进程名兜底（该列表在 QuickFile 里原本用于底部音量条拦截滚轮，不属于悬浮球全屏判定，对窗口矩形未盖满显示器的游戏也按全屏处理）；状态变化只记原子 `DESK_FS_HIDDEN` 并 `wake()` 界面线程，由 `App::update` 里 `show_desk` 条件走既有 `close_window`/`open_window` 路径关闭与恢复（不新建显示逻辑，不丢配置坐标）；桌面歌词窗口关闭后沿用上次缓存的显示器 `rcMonitor` 继续判断何时退出全屏，重开仍走 `ensure_desk_placed` 摆回原位。
- **透明歌词窗拖拽别用 `ui.drag_window()`，位置坐标注意逻辑/物理换算**：winit 的 `drag_window()` 走 `PostMessage(WM_NCLBUTTONDOWN, HTCAPTION)` 进入系统模态移动循环，叠加点击穿透切换/分层窗口容易丢松手事件；且 cpui 的 `Response::pressed()` 是按住期间持续为真而不是单帧点击。改为手动拖拽：`GetCursorPos` 读物理光标位移除以 `window_monitor().scale` 得到逻辑位移累加后调 `ui.set_window_position`，`GetAsyncKeyState(VK_LBUTTON)` 判定松手当帧立即推 `Moved` 并 `save_cfg()`。125% 缩放下坐标对账：`ui.window_position()`/`set_window_position`/`Monitor.work_area` 都是**逻辑像素**（物理 2560×1440、DPI 1.25 → 逻辑 2048×1152、逻辑工作区 `0,0,2048,1112`），而 PMv2 下 Python `GetWindowRect` 是**物理像素**，两者相差 `scale=1.25` 倍（例如配置 `dl_y=1074` 本来就是合法逻辑坐标，对应物理 y=1343、底边 1386 < 物理工作区 1390）。测试隔离替换 exe 内互斥锁/窗口类名字符串时必须**严格等长**（替换前先断言 `len(old)==len(new)`，写回后再断言总字节数不变），否则二进制偏移损坏进程直接起不来。

## 开源协议与致谢

本项目遵循 **MIT** 协议开源。

- [CPUI](https://github.com/DEEIX-AI/cpui)：基于 CPUI 0.5.0 纯 CPU 渲染 UI 框架构建界面。
- [lrclib.net](https://lrclib.net/)：歌词搜索数据来源。
- [hanconv](https://crates.io/crates/hanconv)：纯 Rust 繁简转换（歌词保存「繁转简」）。
