# Kototerm

自用优先的 Rust 原生终端，先在 macOS 上做出日常可用的基础功能，再根据实际工作需要扩展。减少对付费工具的依赖，同时控制开发与维护成本。

## 当前状态（2026-12-25）

界面是一个极简的传统终端：一条标题栏加一整块字符网格，键盘输入直接交给 shell。只有一个会话时没有任何多余的东西；开了第二个会话，左侧才出现带状态的会话侧栏，Cmd+P 可以呼出所有会话的总览。GPUI 通过 GPUI Kit 1.0.0（GPUI 0.3.0）引入。

已经实现：

- **窗口**：GPUI 原生窗口，不使用 WebView。整个界面同一底色，只用细线分区；28 像素高的透明标题栏里只有当前目录。
- **多会话**：Cmd+T 或加号新开会话，沿用当前会话的目录。侧栏每个会话一行：细签表示状态（灰色空闲、蓝色有命令在跑、绿色表示在后台跑完还没看过、红色表示最近一条命令失败、没有签表示 shell 已结束），随后是正在运行的命令或目录名，右边是补充说明（agent 名或所在目录）和切换用的数字。Cmd+1…9 和 Cmd+Shift+[ ／ ] 切换，Cmd+W 关闭当前会话，Cmd+B 收起或展开侧栏（收起时标题栏右侧显示“2/4”）。
- **供 agent 使用**：其他程序可以通过本地控制接口打开会话、执行命令，拿到结构化的结果（命令、输出文字、退出码、耗时），见下面的“供 agent 使用”一节。agent 打开的会话和你自己的会话出现在同一个侧栏里，带打开者的名字。
- **总览**：Cmd+P 浮出一个小面板，列出所有会话的状态、标题和目录，下方预览选中会话的最后几行；直接输入文字（含中文输入法）按标题和目录筛选，方向键选择，回车切换。
- **会话**：通过 portable-pty 启动账户默认登录 shell（不受父进程 `SHELL` 影响），从 Finder／Dock 启动时改从家目录开始。shell 正常退出时会话随之移除，最后一个会话结束时关窗；异常退出或出错时保留最后的屏幕并在底部说明原因。Cmd+Q 和关闭按钮先回收所有 shell 再关窗。
- **渲染**：Alacritty 解析器维护字符网格，按“布局计划 → 绘制”两步渲染。支持 256 色与真彩色、粗体、斜体、下划线、波浪线、删除线、反显和暗色，中文双格与组合字符；程序通过 OSC 4/10/11/12 改写的颜色优先于主题。光标默认是一条细竖线，程序可以改成方块或下划线；窗口失焦时竖线变淡，其他形状变为空心框。
- **键盘**：普通字符、回车、退格、Tab／Shift+Tab、方向键、Home／End／Delete、PageUp／PageDown 和 Ctrl 组合键。Cmd+←／→ 到行首行尾，Cmd+退格删到行首；Option+←／→ 按词移动，Option+退格按词删除；其余 Option 组合仍输入系统的特殊字符。功能键和带修饰键的方向键按 xterm 编码；程序请求扩展键盘协议（kitty keyboard protocol）时按协议编码，因此在 Claude Code 等程序里 Shift+回车是换行而不是提交。
- **中文输入法**：接入平台输入法接口，拼音以带下划线的组字文字叠加在光标处，候选框跟随光标，选词后写入 shell。组字中的 Enter、Esc、退格由输入法处理。
- **选择与剪贴板**：拖选按字符，双击按词，三击按行；Cmd+C 复制，Cmd+V 粘贴（按程序是否启用 bracketed paste 处理换行）。
- **回看**：保留最近 10000 行历史。滚轮或触控板回看时右上角显示距离底部的行数，右侧出现细滚动条；输入或粘贴时回到底部。Cmd+K 清空屏幕和历史。
- **全屏程序**：在 less、man、vim 等备用屏幕程序里，滚轮转成上下方向键。
- **鼠标**：程序请求鼠标事件时（例如 Codex、开启鼠标的 vim、htop），点击、拖动、移动和滚轮转给程序；按住 Shift 则由终端处理，可以照常选择和复制。正在回看历史时鼠标也归终端。
- **OSC 52**：程序（包括远程主机上的 vim、tmux）可以写入系统剪贴板，但只有正在看的会话有效；读取剪贴板的请求一律不回应。
- **尺寸**：按窗口可用区域计算行列，同时更新网格与 PTY 尺寸，已有长行随列数重排；调整窗口时屏幕中央短暂显示行列数。
- **zsh 集成**：账户默认 shell 为 zsh 时，用会话私有的临时启动文件自动加载 `scripts/zsh-integration.zsh`，不修改用户配置。它通过 OSC 7 报告当前目录（标题栏随 `cd` 更新），通过 OSC 133 报告命令开始、结束和退出码，并在命令开始前报告命令文字供会话列表显示。其他 shell 保持原样启动。

当前限制：

- 本轮界面尚未经人手在 macOS 上逐项确认，见[验证记录](docs/verification-log.md)。
- 鼠标只转发左、中、右键和纵向滚轮，不转发横向滚动和侧键。
- 只有一套主题“藍染”（墨色底、纸白字、朱红光标）和固定的 12 号字体，没有设置界面。等宽字体是从系统“终端”应用载入的 SF Mono，中文优先用霞鹜文楷等宽（装了的话），否则是苹方。已升级到 GPUI Kit，可以直接使用其组件来做设置页，但尚未接入。
- 单窗口，没有分屏；会话不能重命名、拖动排序或分组，关闭应用后不恢复。没有历史搜索、拖选自动滚动和矩形选择。
- 会话状态依赖 zsh 集成：其他 shell、SSH 到远程主机之后以及嵌套 shell 里的命令，色点和标题不会变化（SSH 会话在本地显示为一条正在运行的 `ssh …` 命令）。
- 命令记录目前只用于会话状态和控制接口，还没有用在网格里（例如跳到上一条命令、标出失败的命令）。
- 控制接口只在有 zsh 集成的会话里知道命令何时结束；其他 shell 和 SSH 之后的远程命令只能用 `send` 和 `screen` 直接读写。多行命令的记录只保留第一行作为命令文字。MCP 服务只提供工具，没有资源和通知：后台命令结束时不会主动告诉 agent，需要它自己 `terminal_wait`。
- 当前目录只在集成的 zsh 中跟随 `cd`；其他 shell、SSH 和嵌套 shell 显示启动目录。
- 颜色查询、焦点事件和 xterm 的 modifyOtherKeys 未处理；没有请求扩展键盘协议的程序里，Shift+回车与回车相同（Option+回车发送带 Meta 的回车）。
- 平台相关代码仅支持 macOS。强制杀死应用可能留下 `/tmp/kototerm-zsh-*` 临时目录。

## 运行

需要 Rust 和完整 Xcode／Metal 工具链。在项目目录执行：

```sh
cargo run
```

若构建报 `missing Metal Toolchain`，安装 Xcode 官方组件后重试：

```sh
xcodebuild -downloadComponent MetalToolchain
```

## 安装为应用

```sh
scripts/bundle.sh --install
```

构建 release 版并安装到 `/Applications/Kototerm.app`，同时把 `~/.local/bin/kotoctl` 链接到应用里的 `kotoctl`，这个路径在重新安装和 `cargo clean` 之后保持不变。不带参数时只生成 `target/bundle/Kototerm.app`。重新安装前要先退出正在运行的 Kototerm。

签名优先用本机的 Apple Development 证书，没有时用临时签名；没有公证，只适合在自己的机器上用。图标源文件是 `assets/Kototerm.icon`（Icon Composer 格式），编译它需要 Xcode 26 或更新版本。

## 检查

```sh
cargo fmt --all --check
cargo test
cargo build
```

当前共 65 个单元测试和 3 个真实 PTY 集成测试。每轮的测试范围和原生窗口检查见[验证记录](docs/verification-log.md)。

旧的有限采集示例继续保留，便于诊断 PTY 与解析链路：

```sh
cargo run --example pty_roundtrip
```

## 供 agent 使用

编码 agent 自带的 shell 工具每次执行都是一个看不见的子进程。让它改用这个终端，你能在侧栏里看到它开了哪些会话、正在跑什么、哪条失败了，随时切过去看或接手；它拿到的也不是一屏字符，而是每条命令的输出文字和退出码。

安装应用后可以直接使用命令行客户端 `kotoctl`（开发时是 `target/debug/kotoctl`）：

```bash
kotoctl open --name claude --cwd ~/project    # 新开一个会话，返回编号，例如 1
kotoctl run 1 -- cargo test                   # 执行并等待结束，返回 JSON
kotoctl run 1 --text -- cargo test            # 只打印输出，并沿用命令的退出码
kotoctl run 1 --timeout 5 -- npm run dev      # 超时只是不再等，命令继续运行
kotoctl wait 1                                # 等正在运行的命令结束
kotoctl send 1 --enter y                      # 回答交互式程序
kotoctl interrupt 1                           # Ctrl+C
kotoctl screen 1                              # 当前屏幕上的文字
kotoctl history 1 --limit 5                   # 最近的命令记录
kotoctl list                                  # 所有会话及其状态
kotoctl close 1
```

### 作为 MCP 工具

`kotoctl mcp` 是一个走标准输入输出的 MCP 服务，把上面的操作变成 agent 可以直接调用的工具：`terminal_open`、`terminal_run`、`terminal_wait`、`terminal_send`、`terminal_interrupt`、`terminal_screen`、`terminal_history`、`terminal_list`、`terminal_close`。以 Claude Code 为例，注册一次，所有项目可用：

```bash
claude mcp add --scope user kototerm -- /Applications/Kototerm.app/Contents/MacOS/kotoctl mcp
```

其他支持 MCP 的客户端在各自的配置里把命令设为 `kotoctl`、参数设为 `mcp` 即可。会话在侧栏里显示的名字默认取客户端的名字。终端没有运行时工具调用会报错说明，重新打开终端后不需要重启 agent。

`terminal_run` 返回给模型的是一段文字，第一行是结果，后面是输出：

```text
[exit 1 · 17ms · /Users/me/project]
$ ls /no-such-dir
ls: /no-such-dir: No such file or directory
```

命令失败不算工具失败，模型照常看到输出和退出码；只有接口本身拒绝（会话正忙、无权写入、终端未运行）才标记为错误。

### 命令行的 JSON 结果

`run` 的结果：

```json
{
  "record": {
    "sequence": 1,
    "command": "echo hello; ls Cargo.toml",
    "cwd": "/Users/me/project",
    "output": "hello\nCargo.toml",
    "exit_code": 0,
    "running": false,
    "truncated": false,
    "fullscreen": false,
    "duration_ms": 17
  },
  "timed_out": false,
  "ok": true
}
```

规则：

- **读取对所有会话开放，输入只对自己打开的会话开放。** agent 可以看你的会话里发生了什么，但不能往里面打字或把它关掉。
- 会话在后台打开，不会抢走你正在看的会话。
- 会话正在运行命令时 `run` 直接报错而不是排队；用 `wait` 等它结束。
- 输出是去掉颜色等控制序列后的文字，进度条只保留最后一次；超过 256 KiB 时保留末尾并标记 `truncated`。全屏程序（vim、less）的画面不计入输出，记录会标记 `fullscreen`。每个会话保留最近 200 条记录。
- 接口是一个 Unix socket，位于 `~/Library/Application Support/Kototerm/`，目录和 socket 只有当前用户可以访问，不监听网络。会话里的程序可以从环境变量 `KOTOTERM_SOCKET` 和 `KOTOTERM_SESSION` 得到接口位置和自己的会话编号。协议是一行一个 JSON，见 [架构说明](docs/architecture.md)。

## 实现

| 文件 | 职责 |
|---|---|
| `src/main.rs` | 应用与窗口入口，注册全局主题、透明标题栏 |
| `src/theme.rs` | 设计令牌：界面颜色、ANSI 调色板、字体、尺寸，以及颜色混合工具 |
| `src/view.rs` | 窗口：会话的新建、切换与关闭，行列尺寸，以及各部分界面的组合 |
| `src/view/input.rs` | 键盘快捷键、粘贴和平台输入法接口 |
| `src/view/pointer.rs` | 鼠标和滚轮：转给程序，或用来选择文字和回看历史 |
| `src/view/terminal.rs` | 当前会话的网格区域和浮层 |
| `src/view/frame.rs` | 标题栏和会话侧栏 |
| `src/view/switcher.rs` | Cmd+P 总览 |
| `src/view/remote.rs` | 控制接口在界面线程的一侧 |
| `src/pane.rs` | 一个会话：shell 进程、字符网格、状态判断和屏幕预览 |
| `src/grid.rs` | 网格布局计划（背景条合并、文字段合并、光标）与绘制；布局部分为纯函数并有单元测试 |
| `src/keys.rs` | 按键、粘贴和滚轮到终端字节／行数的转换，以及哪些按键交给输入法 |
| `src/mouse.rs` | 鼠标事件到终端字节的转换 |
| `src/ime.rs` | 输入法组字状态与 UTF-16／UTF-8 偏移换算 |
| `src/chrome.rs` | 路径缩写等外框展示规则 |
| `src/pty.rs` | PTY 启动、有序的输入／尺寸队列、读取线程和进程回收 |
| `src/screen.rs` | 网格尺寸计算、Alacritty 屏幕初始化、诊断与解析／重排测试 |
| `src/shell_observer.rs` | 从输出流中解析 OSC 133、OSC 7 和命令文字，保存命令状态、退出码和当前目录，并把每条命令的输出整理成记录 |
| `src/control.rs` | 本地控制接口：Unix socket 服务、协议，以及由轮询组合出的 `run` 和 `wait` |
| `src/mcp.rs` | MCP 服务：把控制接口的操作转换成工具，并把结果写成模型好读的文字 |
| `src/bin/kotoctl.rs` | 控制接口的命令行客户端；`kotoctl mcp` 以 MCP 服务方式运行 |
| `src/zsh_startup.rs` | 会话私有启动文件、恢复用户配置目录、首个提示符加载内嵌脚本 |
| `scripts/bundle.sh` | 构建、签名并安装 Kototerm.app |
| `scripts/zsh-integration.zsh` | zsh 的 preexec／precmd hook，发出 OSC 133、OSC 7 和命令文字 |
| `tests/interactive_pty.rs` | 真实 shell 的连续输入输出、尺寸通知、命令通知与退出回收测试 |

数据流：`按键／输入法／粘贴 → 有序 PTY 队列 → shell 或前台程序 → 读取线程 → 有界输出通道 → Alacritty 网格 + ShellObserver → 绘制`。结构与设计取舍见[架构说明](docs/architecture.md)。

`experiments/settings-preview/` 是早先用 GPUI Kit 0.8.0 做的独立设置页样板，可作为日后接入设置页的参考；其说明里“与主程序不兼容”的结论针对的是升级前的 GPUI 0.2.2。

## 接下来

目标是替换日常使用的 Termius 和 Warp，但保持本地优先、配置即文件、不绑账号。

1. 在 macOS 上人手确认多会话、输入法和各项快捷键，按反馈调整外观。
2. agent 接口：一键注册 MCP；用户接手 agent 会话、agent 请求用户确认的交互；命令结束时主动通知 agent。
3. 命令感知：在网格里跳到上一条命令、标出失败的命令、复制某条命令的输出、长命令结束时通知。
4. 主机列表：总览同时作为命令面板，搜索 `~/.ssh/config` 里的主机并在新会话中用系统 `ssh` 连接。
5. 项目文件与命令片段：一个可以放进仓库的文件定义一组会话、主机和常用命令。
6. 字体与主题设置、SFTP 面板。

AI 的做法是让现有的 agent 使用这个终端，而不是在终端里再做一个对话框。账号和云同步不在范围内。
