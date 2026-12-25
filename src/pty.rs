// 当前只采集一次 ls → exit；不是持续运行的会话管理器。
use crate::screen;

pub fn capture_ls() -> anyhow::Result<Vec<u8>> {
    use anyhow::{Context, bail, ensure};
    use portable_pty::{CommandBuilder, PtySize, native_pty_system};
    use std::io::{Read, Write};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    const TIMEOUT: Duration = Duration::from_secs(20);
    const MAX_OUTPUT: u64 = 1024 * 1024;

    // master 是应用端，slave 是 shell 端。尺寸以字符的行、列表示。
    let pair = native_pty_system().openpty(PtySize {
        rows: screen::ROWS,
        cols: screen::COLUMNS,
        pixel_width: 0,
        pixel_height: 0,
    })?;
    let reader = pair.master.try_clone_reader()?;
    let mut writer = pair.master.take_writer()?;

    let mut command = CommandBuilder::new_default_prog();
    // portable-pty 默认优先使用 SHELL 环境变量；这里改为查询账户默认 shell。
    // macOS 的查询封装在依赖中，不在项目中复制 passwd/unsafe 代码。
    command.env_remove("SHELL");
    command.cwd(std::env::current_dir()?);
    // 本例没有终端解析器，不宣称支持颜色、光标查询等高级能力。
    command.env("TERM", "dumb");
    println!("Default shell: {} (login shell)", command.get_shell());
    let mut child = pair.slave.spawn_command(command)?;
    println!(
        "Shell PID: {:?}; PTY size: {} columns x {} rows",
        child.process_id(),
        screen::COLUMNS,
        screen::ROWS
    );
    // 父进程不能继续持有 slave，否则 shell 退出后 reader 可能收不到 EOF。
    drop(pair.slave);

    let (tx, rx) = mpsc::channel();
    let reader_thread = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        // 同时读取，避免等待子进程时 PTY 输出缓冲区塞满。
        // 多读一个字节，以便区分正常 EOF 和超过本例的输出上限。
        let result = reader.take(MAX_OUTPUT + 1).read_to_end(&mut bytes);
        let _ = tx.send(result.map(|_| bytes));
    });

    // spawn 后的错误统一走下面的清理分支，不能直接用 ? 提前遗留 shell。
    let result = (|| -> anyhow::Result<Vec<u8>> {
        let deadline = Instant::now() + TIMEOUT;
        println!("Sending: ls + Enter, then exit + Enter");
        // 不用 shell -c：命令由应用写入 PTY，交给交互式 shell 读取和解释。
        // 两行相当于粘贴两条命令；exit 是本次有限验证的收尾。
        writer.write_all(b"ls\rexit\r")?;
        writer.flush()?;

        let bytes = rx
            .recv_timeout(TIMEOUT)
            .context("等待 PTY 输出结束超时或读取线程断开")??;
        ensure!(
            bytes.len() <= MAX_OUTPUT as usize,
            "PTY 输出超过 1 MiB 上限"
        );
        // EOF 和子进程退出是两件事，单独确认并回收退出状态。
        loop {
            if let Some(status) = child.try_wait()? {
                println!("--- Shell exit: {status} (reaped) ---");
                ensure!(status.success(), "shell 以非零状态退出");
                return Ok(bytes);
            }
            if Instant::now() >= deadline {
                bail!("等待 shell 退出超时");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    })();

    if result.is_err() {
        // Unix 下 portable-pty 先发 SIGHUP，必要时再强制终止直接子进程。
        // 这不是完整进程树管理；本例只运行短命令 ls。
        child.kill().context("验证失败后终止 shell 失败")?;
        child.wait().context("回收 shell 失败")?;
    }
    drop(writer);
    drop(pair.master);
    // 成功时输出已收齐，线程会立即结束；超时路径不无期限等待后台读取。
    if result.is_ok() {
        reader_thread
            .join()
            .map_err(|_| anyhow::anyhow!("PTY 读取线程异常退出"))?;
    }
    result
}

/// 从 Finder／Dock 启动时环境里没有 LANG，程序会按 ASCII 处理中文。macOS 只在
/// `/etc/zprofile` 里为 zsh 补上 C.UTF-8；这里用同一个值覆盖 fish 等其他 shell。
/// 用户在任何一处设置过字符集时都不改动。
fn set_default_locale(command: &mut portable_pty::CommandBuilder) {
    let configured = ["LC_ALL", "LC_CTYPE", "LANG"]
        .iter()
        .any(|name| command.get_env(name).is_some_and(|value| !value.is_empty()));
    if !configured {
        command.env("LANG", "C.UTF-8");
    }
}

/// shell 的起始目录。从 Finder／Dock 启动时进程目录是 `/`，此时改用家目录，
/// 与系统终端的习惯一致；命令行启动仍保留调用者所在目录。
pub fn launch_directory() -> std::path::PathBuf {
    choose_launch_directory(std::env::current_dir().ok(), std::env::var_os("HOME"))
}

fn choose_launch_directory(
    current: Option<std::path::PathBuf>,
    home: Option<std::ffi::OsString>,
) -> std::path::PathBuf {
    let home = home
        .filter(|home| !home.is_empty())
        .map(std::path::PathBuf::from);
    match current {
        Some(current) if current != std::path::Path::new("/") => current,
        _ => home.unwrap_or_else(|| "/".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::{choose_launch_directory, set_default_locale};
    use portable_pty::CommandBuilder;
    use std::path::PathBuf;

    #[test]
    fn locale_falls_back_to_utf8_only_when_unset() {
        let locale = |variables: &[(&str, &str)]| {
            let mut command = CommandBuilder::new("/bin/sh");
            command.env_clear();
            for (name, value) in variables {
                command.env(name, value);
            }
            set_default_locale(&mut command);
            command
                .get_env("LANG")
                .map(|value| value.to_string_lossy().into_owned())
        };
        assert_eq!(locale(&[]).as_deref(), Some("C.UTF-8"));
        assert_eq!(locale(&[("LANG", "")]).as_deref(), Some("C.UTF-8"));
        assert_eq!(
            locale(&[("LANG", "ja_JP.UTF-8")]).as_deref(),
            Some("ja_JP.UTF-8")
        );
        assert_eq!(locale(&[("LC_ALL", "zh_CN.UTF-8")]), None);
    }

    #[test]
    fn root_launch_directory_falls_back_to_home() {
        let home = Some("/Users/me".into());
        assert_eq!(
            choose_launch_directory(Some("/work".into()), home.clone()),
            PathBuf::from("/work")
        );
        assert_eq!(
            choose_launch_directory(Some("/".into()), home.clone()),
            PathBuf::from("/Users/me")
        );
        assert_eq!(
            choose_launch_directory(None, home),
            PathBuf::from("/Users/me")
        );
        assert_eq!(
            choose_launch_directory(Some("/".into()), None),
            PathBuf::from("/")
        );
    }
}

// 单窗口的持续 PTY；阻塞读写和进程回收均在后台线程。
use std::sync::mpsc::{self, Sender};

pub enum Event {
    Started { shell: String, pid: Option<u32> },
    Output(Vec<u8>),
    Exited(String),
    Failed(String),
}

enum Command {
    Write(Vec<u8>),
    Resize(screen::GridSize),
    /// 读取线程遇到 EOF 或错误：shell 多半已退出，尽快回收。
    ReaderClosed,
    Shutdown,
}

/// 写入与尺寸变化共用一个有序队列，保证 shell 按发出的顺序看到它们。
#[derive(Clone)]
pub struct Input(Sender<Command>);

impl Input {
    pub fn write(&self, bytes: &[u8]) -> anyhow::Result<()> {
        self.0.send(Command::Write(bytes.to_vec()))?;
        Ok(())
    }

    pub fn resize(&self, size: screen::GridSize) -> anyhow::Result<()> {
        self.0.send(Command::Resize(size))?;
        Ok(())
    }
}

#[derive(Clone)]
pub struct Shutdown {
    input: Input,
    done: async_channel::Receiver<()>,
}

impl Shutdown {
    pub fn request(&self) {
        let _ = self.input.0.send(Command::Shutdown);
    }

    pub async fn wait(&self) {
        // 后台线程结束时 sender 被释放，所有等待者都会被唤醒。
        let _ = self.done.recv().await;
    }
}

pub struct Session {
    pub input: Input,
    pub shutdown: Shutdown,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.shutdown.request();
    }
}

impl Session {
    pub fn start() -> anyhow::Result<(Self, async_channel::Receiver<Event>)> {
        Self::start_with_size(screen::GridSize::default())
    }

    pub fn start_with_size(
        size: screen::GridSize,
    ) -> anyhow::Result<(Self, async_channel::Receiver<Event>)> {
        Self::start_in(size, launch_directory(), Vec::new())
    }

    /// 在指定目录启动 shell；新会话用它沿用当前会话的目录。
    /// `environment` 是额外传给 shell 的环境变量。
    pub fn start_in(
        size: screen::GridSize,
        directory: std::path::PathBuf,
        environment: Vec<(String, String)>,
    ) -> anyhow::Result<(Self, async_channel::Receiver<Event>)> {
        let (commands, command_rx) = mpsc::channel();
        let (events, event_rx) = async_channel::bounded(64);
        let (done, done_rx) = async_channel::bounded::<()>(1);
        let reader_commands = commands.clone();
        std::thread::Builder::new()
            .name("pty-session".into())
            .spawn(move || {
                if let Err(error) = run_session(
                    command_rx,
                    reader_commands,
                    &events,
                    size,
                    directory,
                    environment,
                ) {
                    let _ = events.send_blocking(Event::Failed(format!("{error:#}")));
                }
                drop(done);
            })?;
        let input = Input(commands);
        let shutdown = Shutdown {
            input: input.clone(),
            done: done_rx,
        };
        Ok((Self { input, shutdown }, event_rx))
    }
}

fn run_session(
    commands: mpsc::Receiver<Command>,
    reader_commands: Sender<Command>,
    events: &async_channel::Sender<Event>,
    size: screen::GridSize,
    directory: std::path::PathBuf,
    environment: Vec<(String, String)>,
) -> anyhow::Result<()> {
    use anyhow::Context;
    use portable_pty::{CommandBuilder, PtySize, native_pty_system};
    use std::io::{Read, Write};
    use std::time::Duration;

    let pty_size = |size: screen::GridSize| PtySize {
        rows: size.rows,
        cols: size.columns,
        pixel_width: 0,
        pixel_height: 0,
    };
    let pair = native_pty_system().openpty(pty_size(size))?;
    let mut reader = pair.master.try_clone_reader()?;
    let mut writer = pair.master.take_writer()?;
    let mut command = CommandBuilder::new_default_prog();
    command.env_remove("SHELL");
    // 目录可能已被删除（例如沿用的是上一个会话的目录），此时退回默认起始目录。
    command.cwd(if directory.is_dir() {
        directory
    } else {
        launch_directory()
    });
    command.env("TERM", "xterm-256color");
    command.env("COLORTERM", "truecolor");
    command.env("TERM_PROGRAM", "Kototerm");
    set_default_locale(&mut command);
    for (name, value) in environment {
        command.env(name, value);
    }
    let shell = command.get_shell();
    // 临时启动文件的生命周期覆盖 shell 启动与退出；错误路径也由 TempDir 自动清理。
    let _startup = match crate::zsh_startup::configure(&mut command) {
        Ok(startup) => startup,
        Err(error) => {
            eprintln!("zsh 集成不可用，保持普通终端：{error:#}");
            None
        }
    };
    let mut child = pair.slave.spawn_command(command)?;
    drop(pair.slave);
    eprintln!("PTY started: {shell}, pid={:?}", child.process_id());
    let _ = events.try_send(Event::Started {
        shell,
        pid: child.process_id(),
    });

    let output = events.clone();
    let reader_thread = std::thread::spawn(move || {
        let mut buffer = [0; 8192];
        loop {
            match reader.read(&mut buffer) {
                Ok(0) => break,
                Ok(count) => {
                    if output
                        .send_blocking(Event::Output(buffer[..count].to_vec()))
                        .is_err()
                    {
                        break;
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                // shell 退出后 macOS 的 master 读取返回 EIO，等同 EOF。
                Err(_) => break,
            }
        }
        let _ = reader_commands.send(Command::ReaderClosed);
    });

    // 空闲时不轮询：输入、尺寸变化和读取结束都会唤醒这里。慢速兜底检查只针对
    // 后台进程继续占着终端、shell 已退出却收不到 EOF 的情况。
    const IDLE_CHECK: Duration = Duration::from_millis(500);
    const REAP_CHECK: Duration = Duration::from_millis(10);
    let mut interval = IDLE_CHECK;
    let io_result = (|| -> anyhow::Result<()> {
        loop {
            match commands.recv_timeout(interval) {
                Ok(Command::Write(bytes)) => {
                    writer.write_all(&bytes)?;
                    writer.flush()?;
                    continue;
                }
                Ok(Command::Resize(size)) => {
                    pair.master.resize(pty_size(size))?;
                    continue;
                }
                Ok(Command::ReaderClosed) => interval = REAP_CHECK,
                Ok(Command::Shutdown) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
            if child.try_wait()?.is_some() {
                break;
            }
        }
        Ok(())
    })();
    // 无论写入失败、用户关闭窗口还是 shell 自行退出，都走相同回收路径。
    if child.try_wait()?.is_none() {
        child.kill().context("终止 shell 失败")?;
    }
    let status = child.wait().context("回收 shell 失败")?;
    eprintln!("PTY exited: {status} (reaped)");
    drop(writer);
    drop(pair.master);
    let _ = events.send_blocking(Event::Exited(status.to_string()));
    // 不因任意继承了 slave 的后台进程而无限等待。
    if reader_thread.is_finished() {
        let _ = reader_thread.join();
    }
    io_result
}
