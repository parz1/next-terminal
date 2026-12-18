#![cfg(target_os = "macos")]

use next_terminal::pty::{Event, Session};
use std::time::{Duration, Instant};

fn wait_for(events: &async_channel::Receiver<Event>, marker: &str) {
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut output = Vec::new();
    while Instant::now() < deadline {
        match events.try_recv() {
            Ok(Event::Output(bytes)) => {
                output.extend(bytes);
                if String::from_utf8_lossy(&output).contains(marker) {
                    return;
                }
            }
            Ok(Event::Failed(error)) => panic!("{error}"),
            Ok(Event::Exited(status)) => panic!("shell exited early: {status}"),
            Ok(_) => {}
            Err(async_channel::TryRecvError::Empty) => {
                std::thread::sleep(Duration::from_millis(10))
            }
            Err(error) => panic!("{error}"),
        }
    }
    panic!(
        "timeout waiting for {marker}: {}",
        String::from_utf8_lossy(&output)
    );
}

#[test]
fn real_shell_accepts_multiple_commands_and_exits() {
    let (session, events) = Session::start().unwrap();
    // 分开写参数，防止输入回显被误判为执行结果；同时确认 stdin/stdout 真正连接 TTY。
    session
        .input
        .write(b"test -t 0 && test -t 1 && printf '%s%s\\n' 'PTY_' 'FIRST_8324'\r")
        .unwrap();
    wait_for(&events, "PTY_FIRST_8324\r\n");
    session
        .input
        .write(b"printf '%s%s\\n' 'PTY_' 'SECOND_8324'\r")
        .unwrap();
    wait_for(&events, "PTY_SECOND_8324\r\n");
    session.input.write(b"exit\r").unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        match events.try_recv() {
            Ok(Event::Exited(status)) => {
                assert_eq!(status, "Success");
                return;
            }
            Ok(Event::Failed(error)) => panic!("{error}"),
            _ => std::thread::sleep(Duration::from_millis(10)),
        }
    }
    panic!("shell was not reaped after exit");
}

#[test]
fn resizing_updates_tty_size_and_notifies_the_shell() {
    use next_terminal::screen::GridSize;
    let (session, events) = Session::start_with_size(GridSize {
        columns: 40,
        rows: 8,
    })
    .unwrap();
    session.input.write(b"stty size\r").unwrap();
    wait_for(&events, "8 40\r\n");
    session.input.write(b"trap 'printf \"%s%s\\n\" \"WINCH_\" \"8324\"' WINCH; printf '%s%s\\n' 'SIZE_' 'READY_8324'\r").unwrap();
    wait_for(&events, "SIZE_READY_8324\r\n");

    session
        .input
        .resize(GridSize {
            columns: 63,
            rows: 17,
        })
        .unwrap();
    wait_for(&events, "WINCH_8324\r\n");
    session.input.write(b"stty size\r").unwrap();
    wait_for(&events, "17 63\r\n");

    session
        .input
        .resize(GridSize {
            columns: 28,
            rows: 9,
        })
        .unwrap();
    wait_for(&events, "WINCH_8324\r\n");
    session.input.write(b"stty size\r").unwrap();
    wait_for(&events, "9 28\r\n");
    session.input.write(b"exit\r").unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        match events.try_recv() {
            Ok(Event::Exited(status)) => {
                assert_eq!(status, "Success");
                return;
            }
            Ok(Event::Failed(error)) => panic!("{error}"),
            _ => std::thread::sleep(Duration::from_millis(10)),
        }
    }
    panic!("shell was not reaped after resize test");
}

#[test]
fn zsh_notifications_report_command_lifecycle() {
    use next_terminal::shell_observer::{ShellMark, ShellObserver};

    let (session, events) = Session::start().unwrap();
    let mut observer = ShellObserver::default();
    let mut marks = Vec::new();
    let mut output = Vec::new();
    let mut collect_until = |expected: &[ShellMark], text: &str| {
        let deadline = Instant::now() + Duration::from_secs(20);
        marks.clear();
        output.clear();
        while Instant::now() < deadline {
            match events.try_recv() {
                Ok(Event::Started { shell, .. }) => assert_eq!(shell, "/bin/zsh"),
                Ok(Event::Output(bytes)) => {
                    observer.advance(&bytes, |mark| {
                        if matches!(
                            mark,
                            ShellMark::PromptStarted
                                | ShellMark::CommandStarted
                                | ShellMark::CommandFinished(_)
                        ) {
                            marks.push(mark);
                        }
                    });
                    output.extend(bytes);
                    if marks.ends_with(expected) && String::from_utf8_lossy(&output).contains(text)
                    {
                        assert_eq!(marks, expected);
                        return;
                    }
                }
                Ok(Event::Failed(error)) => panic!("{error}"),
                Ok(Event::Exited(status)) => panic!("shell exited early: {status}"),
                Err(async_channel::TryRecvError::Empty) => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(error) => panic!("{error}"),
            }
        }
        panic!(
            "missing {expected:?}, got {marks:?}: {}",
            String::from_utf8_lossy(&output)
        );
    };

    let script = format!("{}/scripts/zsh-integration.zsh", env!("CARGO_MANIFEST_DIR"));
    // 不发送 source：第一个提示符必须由自动加载产生通知。
    collect_until(&[ShellMark::PromptStarted], "");
    // 重复安装仍只得到一次 C / D / A；两个参数防止把回显误判为结果。
    session
        .input
        .write(
            format!(
                "source '{}'; printf '%s%s\\n' 'HOOK_' 'OK_8324'\r",
                script.replace('\'', "'\\''")
            )
            .as_bytes(),
        )
        .unwrap();
    collect_until(
        &[
            ShellMark::CommandStarted,
            ShellMark::CommandFinished(Some(0)),
            ShellMark::PromptStarted,
        ],
        "HOOK_OK_8324\r\n",
    );
    session.input.write(b"false\r").unwrap();
    collect_until(
        &[
            ShellMark::CommandStarted,
            ShellMark::CommandFinished(Some(1)),
            ShellMark::PromptStarted,
        ],
        "",
    );
    // 无回显 read 期间只收到命令开始，输入临时字符串后才收到结束和主提示符。
    session
        .input
        .write(b"printf '%s%s\\n' 'READ_' 'WAIT_8324'; read -rs reply; [[ $reply == temporary ]]\r")
        .unwrap();
    collect_until(&[ShellMark::CommandStarted], "READ_WAIT_8324\r\n");
    session.input.write(b"temporary\r").unwrap();
    collect_until(
        &[
            ShellMark::CommandFinished(Some(0)),
            ShellMark::PromptStarted,
        ],
        "",
    );
    // preexec 在前台子进程启动之前发生；必须等子进程自己的标记再发送 SIGINT。
    session
        .input
        .write(b"sh -c 'printf \"%s%s\\n\" \"SLEEP_\" \"READY_8324\"; exec sleep 30'\r")
        .unwrap();
    collect_until(&[ShellMark::CommandStarted], "SLEEP_READY_8324\r\n");
    session.input.write(b"\x03").unwrap();
    collect_until(
        &[
            ShellMark::CommandFinished(Some(130)),
            ShellMark::PromptStarted,
        ],
        "",
    );
    session.shutdown.request();
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if let Ok(Event::Exited(_)) = events.try_recv() {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("notification test shell did not shut down");
}
