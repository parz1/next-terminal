//! ntctl：Next Terminal 控制接口的命令行客户端，供脚本和编码 agent 使用。
//! 每个子命令对应一个请求，结果以 JSON 打印到标准输出。
use next_terminal::control;
use serde_json::{Value, json};
use std::io::{BufRead, Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;

const USAGE: &str = "\
ntctl：从命令行或 agent 使用 Next Terminal

用法：ntctl [--socket 路径] <命令> [参数]

  list                              列出所有会话
  open [--cwd 目录] [--name 名字]   新开一个由你控制的会话，返回会话编号
  run <会话> [--timeout 秒] [--text] [--] <命令…>
                                    执行一条命令并等它结束，返回命令、输出和退出码；
                                    命令写成 - 时从标准输入读取（可以多行）
  wait <会话> [--timeout 秒]        等正在运行的命令结束
  send <会话> [--enter] <文字>      直接输入文字（用于回答交互式程序）
  interrupt <会话>                  发送 Ctrl+C
  screen <会话> [--json]            读取当前屏幕上的文字
  history <会话> [--limit 条数]     最近的命令记录
  info <会话>                       会话状态
  close <会话>                      关闭会话
  mcp                               作为 MCP 服务运行（标准输入输出），供 agent 直接调用

你可以读取所有会话，但只能向自己用 open 打开的会话输入或把它关闭。
--text 只打印命令输出，并以命令的退出码退出。
未指定 --socket 时使用环境变量 NEXT_TERMINAL_SOCKET，否则连接正在运行的 Next Terminal。";

fn main() -> ExitCode {
    match run(std::env::args().skip(1).collect()) {
        Ok(code) => code,
        Err(error) => {
            eprintln!("ntctl: {error}");
            ExitCode::from(2)
        }
    }
}

/// 取出 `--name 值` 形式的选项。
fn option(arguments: &mut Vec<String>, name: &str) -> Result<Option<String>, String> {
    let Some(index) = arguments.iter().position(|argument| argument == name) else {
        return Ok(None);
    };
    if index + 1 >= arguments.len() {
        return Err(format!("{name} 后面缺少值"));
    }
    arguments.remove(index);
    Ok(Some(arguments.remove(index)))
}

fn flag(arguments: &mut Vec<String>, name: &str) -> bool {
    match arguments.iter().position(|argument| argument == name) {
        Some(index) => {
            arguments.remove(index);
            true
        }
        None => false,
    }
}

fn number(text: &str, what: &str) -> Result<u64, String> {
    text.parse()
        .map_err(|_| format!("{what} 应当是数字，收到的是 {text:?}"))
}

fn run(mut arguments: Vec<String>) -> Result<ExitCode, String> {
    // `--` 之后的内容原样属于要执行的命令，不参与选项解析。
    let rest = match arguments.iter().position(|argument| argument == "--") {
        Some(index) => {
            let rest = arguments.split_off(index + 1);
            arguments.pop();
            Some(rest)
        }
        None => None,
    };
    if arguments.is_empty() || flag(&mut arguments, "--help") || flag(&mut arguments, "-h") {
        println!("{USAGE}");
        return Ok(ExitCode::SUCCESS);
    }
    let socket = option(&mut arguments, "--socket")?.map(PathBuf::from);
    let command = arguments.remove(0);
    if command == "mcp" {
        return serve_mcp(socket);
    }
    let mut text_only = false;
    let session = |arguments: &mut Vec<String>| -> Result<u64, String> {
        if arguments.is_empty() {
            return Err(format!("{command} 需要会话编号"));
        }
        number(&arguments.remove(0), "会话编号")
    };
    let timeout = |arguments: &mut Vec<String>| -> Result<Option<u64>, String> {
        option(arguments, "--timeout")?
            .map(|seconds| number(&seconds, "--timeout").map(|seconds| seconds * 1000))
            .transpose()
    };
    let request = match command.as_str() {
        "list" => json!({"op": "list"}),
        "open" => json!({
            "op": "open",
            "cwd": option(&mut arguments, "--cwd")?,
            "name": option(&mut arguments, "--name")?,
        }),
        "run" => {
            text_only = flag(&mut arguments, "--text");
            let timeout_ms = timeout(&mut arguments)?;
            let session = session(&mut arguments)?;
            let mut words = rest.clone().unwrap_or_default();
            words.splice(0..0, arguments.drain(..));
            let mut command = words.join(" ");
            if command == "-" {
                command.clear();
                std::io::stdin()
                    .read_to_string(&mut command)
                    .map_err(|error| format!("读取标准输入失败：{error}"))?;
            }
            json!({"op": "run", "session": session, "command": command, "timeout_ms": timeout_ms})
        }
        "wait" => {
            let timeout_ms = timeout(&mut arguments)?;
            json!({"op": "wait", "session": session(&mut arguments)?, "timeout_ms": timeout_ms})
        }
        "send" => {
            let enter = flag(&mut arguments, "--enter");
            let session = session(&mut arguments)?;
            let mut words = rest.clone().unwrap_or_default();
            words.splice(0..0, arguments.drain(..));
            let mut text = words.join(" ");
            if enter {
                text.push('\r');
            }
            json!({"op": "write", "session": session, "text": text})
        }
        "interrupt" => {
            json!({"op": "write", "session": session(&mut arguments)?, "text": "\u{3}"})
        }
        "screen" => {
            text_only = !flag(&mut arguments, "--json");
            json!({"op": "screen", "session": session(&mut arguments)?})
        }
        "history" => {
            let limit = option(&mut arguments, "--limit")?
                .map(|limit| number(&limit, "--limit"))
                .transpose()?;
            json!({"op": "history", "session": session(&mut arguments)?, "limit": limit})
        }
        "info" => json!({"op": "info", "session": session(&mut arguments)?}),
        "close" => json!({"op": "close", "session": session(&mut arguments)?}),
        other => {
            return Err(format!(
                "未知的命令 {other:?}。运行 ntctl --help 查看用法。"
            ));
        }
    };
    if let Some(extra) = arguments.first() {
        return Err(format!("多余的参数 {extra:?}"));
    }
    let socket = socket
        .or_else(control::discover)
        .ok_or("没有找到正在运行的 Next Terminal")?;
    let reply = control::request(&socket, &request)
        .map_err(|error| format!("无法连接 {}：{error}", socket.display()))?;
    if reply["ok"] != Value::Bool(true) {
        eprintln!("ntctl: {}", reply["error"].as_str().unwrap_or("请求失败"));
        return Ok(ExitCode::FAILURE);
    }
    if !text_only {
        println!(
            "{}",
            serde_json::to_string_pretty(&reply).map_err(|error| error.to_string())?
        );
        return Ok(ExitCode::SUCCESS);
    }
    if command == "screen" {
        println!("{}", reply["text"].as_str().unwrap_or_default());
        return Ok(ExitCode::SUCCESS);
    }
    // run --text：像直接执行命令一样，只给输出并沿用退出码。
    let output = reply["record"]["output"].as_str().unwrap_or_default();
    if !output.is_empty() {
        println!("{output}");
    }
    if reply["timed_out"] == Value::Bool(true) {
        eprintln!("ntctl: 等待超时，命令仍在运行");
        return Ok(ExitCode::from(124));
    }
    Ok(match reply["record"]["exit_code"].as_u64() {
        Some(code) => ExitCode::from(code as u8),
        None => ExitCode::SUCCESS,
    })
}

/// 作为 MCP 服务运行：从标准输入逐行读 JSON-RPC 消息，回复写到标准输出。
/// 每次工具调用时才去找终端，所以终端重启后不需要重启这个进程。
fn serve_mcp(socket: Option<PathBuf>) -> Result<ExitCode, String> {
    let mut server = next_terminal::mcp::Server::default();
    let transport = |request: &Value| -> Result<Value, String> {
        let socket = socket
            .clone()
            .or_else(control::discover)
            .ok_or("Next Terminal is not running. Ask the user to open it, then try again.")?;
        control::request(&socket, request)
            .map_err(|error| format!("Cannot reach Next Terminal: {error}"))
    };
    let mut output = std::io::stdout().lock();
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Value>(&line) {
            Ok(message) => server.handle(&message, &transport),
            Err(error) => Some(json!({
                "jsonrpc": "2.0", "id": null,
                "error": {"code": -32700, "message": format!("Parse error: {error}")},
            })),
        };
        if let Some(reply) = reply
            && (writeln!(output, "{reply}").is_err() || output.flush().is_err())
        {
            break;
        }
    }
    Ok(ExitCode::SUCCESS)
}
