//! MCP 服务：把控制接口包装成 Model Context Protocol 的工具，供 Claude Code 等
//! agent 直接调用。传输是标准输入输出上一行一个 JSON-RPC 2.0 消息。
//!
//! 这里只做协议转换，不保存会话状态：每个工具调用对应控制接口的一个请求，
//! 权限仍由终端窗口判断。工具说明用英文写，因为读它的是各家的模型。
use serde_json::{Value, json};

/// 客户端没有给出版本时使用的协议版本。
const DEFAULT_PROTOCOL: &str = "2025-06-18";

pub struct Server {
    /// 打开会话时显示在侧栏里的名字，取自客户端在 initialize 里的自我介绍。
    client: String,
}

impl Default for Server {
    fn default() -> Self {
        Self {
            client: "agent".into(),
        }
    }
}

fn tool(name: &str, description: &str, properties: Value, required: &[&str]) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": {
            "type": "object",
            "properties": properties,
            "required": required,
        },
    })
}

fn tools() -> Value {
    let session = json!({"type": "integer", "description": "Session id returned by terminal_open or terminal_list."});
    let timeout = json!({"type": "number", "description": "Seconds to wait before returning (default 120, max 3600). The command keeps running after a timeout."});
    json!([
        tool(
            "terminal_open",
            "Open a new shell session in the user's Next Terminal window and return its id. The session appears in the user's sidebar, so they can watch what you run and take over. Open one session and reuse it; open more only for things that must run at the same time (a dev server, a watcher).",
            json!({
                "cwd": {"type": "string", "description": "Absolute path of the starting directory. Defaults to the user's home directory."},
                "name": {"type": "string", "description": "Short label shown next to the session. Defaults to your client name."},
            }),
            &[],
        ),
        tool(
            "terminal_run",
            "Run a shell command in one of your sessions and wait for it to finish. Returns the exit code, duration, working directory and the command's output as plain text. State persists between calls (cwd, environment, background jobs). Fails immediately if the session is still running a previous command: use terminal_wait, terminal_send or terminal_interrupt first. Do not use it for full-screen or interactive programs.",
            json!({
                "session": session,
                "command": {"type": "string", "description": "The command line. May span several lines; it is executed as one command."},
                "timeout_seconds": timeout,
            }),
            &["session", "command"],
        ),
        tool(
            "terminal_wait",
            "Wait for the command currently running in a session to finish and return its result. Use after terminal_run timed out.",
            json!({"session": session, "timeout_seconds": timeout}),
            &["session"],
        ),
        tool(
            "terminal_send",
            "Type text into one of your sessions without waiting for anything, for example to answer a prompt from a running program. Follow with terminal_screen to see the effect.",
            json!({
                "session": session,
                "text": {"type": "string", "description": "Text to type."},
                "enter": {"type": "boolean", "description": "Press Enter after the text (default false)."},
            }),
            &["session", "text"],
        ),
        tool(
            "terminal_interrupt",
            "Send Ctrl+C to one of your sessions to stop the running command.",
            json!({"session": session}),
            &["session"],
        ),
        tool(
            "terminal_screen",
            "Read the text currently visible on a session's screen. Works for any session, including the user's own, and for programs whose output terminal_run cannot capture.",
            json!({"session": session}),
            &["session"],
        ),
        tool(
            "terminal_history",
            "List the most recent commands of a session with their output and exit codes. Works for any session, including the user's own: use it to see what the user just ran and what failed.",
            json!({
                "session": session,
                "limit": {"type": "integer", "description": "Number of commands, newest last (default 5, max 200)."},
            }),
            &["session"],
        ),
        tool(
            "terminal_list",
            "List all sessions in the terminal window: id, working directory, whether a command is running, the last exit code, and who opened it. Sessions with a null agent belong to the user and are read-only for you.",
            json!({}),
            &[],
        ),
        tool(
            "terminal_close",
            "Close one of your sessions when you no longer need it.",
            json!({"session": session}),
            &["session"],
        ),
    ])
}

/// 把一条命令记录写成 agent 好读的文字：第一行是结果，后面是输出原文。
fn describe_record(reply: &Value) -> String {
    let record = &reply["record"];
    if record.is_null() {
        return if reply["timed_out"] == true {
            "Timed out before the command started. Check terminal_screen.".into()
        } else {
            "No command has run in this session yet.".into()
        };
    }
    let mut header = Vec::new();
    if reply["timed_out"] == true || record["running"] == true {
        header.push("still running (timed out waiting)".to_owned());
    } else {
        header.push(match record["exit_code"].as_u64() {
            Some(code) => format!("exit {code}"),
            None => "exit code unknown".to_owned(),
        });
    }
    if let Some(duration) = record["duration_ms"].as_u64() {
        header.push(if duration < 1000 {
            format!("{duration}ms")
        } else {
            format!("{:.1}s", duration as f64 / 1000.0)
        });
    }
    if let Some(cwd) = record["cwd"].as_str() {
        header.push(cwd.to_owned());
    }
    if record["truncated"] == true {
        header.push("output truncated, showing the end".to_owned());
    }
    if record["fullscreen"] == true {
        header.push("ran a full-screen program whose display is not included".to_owned());
    }
    let output = record["output"].as_str().unwrap_or_default();
    let command = record["command"].as_str().unwrap_or_default();
    format!(
        "[{}]\n$ {command}\n{}",
        header.join(" · "),
        if output.is_empty() {
            "(no output)"
        } else {
            output
        }
    )
}

fn pretty(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_default()
}

impl Server {
    /// 处理一条 JSON-RPC 消息。`control` 把请求送到终端的控制接口并返回它的回复
    /// （含 `ok` 字段）。通知没有回复，返回 None。
    pub fn handle(
        &mut self,
        message: &Value,
        control: &dyn Fn(&Value) -> Result<Value, String>,
    ) -> Option<Value> {
        let id = message.get("id").filter(|id| !id.is_null())?.clone();
        let result = match message["method"].as_str().unwrap_or_default() {
            "initialize" => {
                if let Some(name) = message["params"]["clientInfo"]["name"].as_str() {
                    self.client = name.to_owned();
                }
                // 版本协商：沿用客户端提出的版本，这里用到的部分在各版本间没有变化。
                let version = message["params"]["protocolVersion"]
                    .as_str()
                    .unwrap_or(DEFAULT_PROTOCOL);
                Ok(json!({
                    "protocolVersion": version,
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "next-terminal", "version": env!("CARGO_PKG_VERSION")},
                    "instructions": "Run shell commands in the user's Next Terminal window instead of a hidden subprocess: the user sees your sessions in their sidebar. Call terminal_open once, then terminal_run with the returned session id. You can read every session but only type into sessions you opened.",
                }))
            }
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({"tools": tools()})),
            "tools/call" => Ok(self.call_tool(&message["params"], control)),
            other => Err(json!({"code": -32601, "message": format!("Method not found: {other}")})),
        };
        Some(match result {
            Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
            Err(error) => json!({"jsonrpc": "2.0", "id": id, "error": error}),
        })
    }

    /// 工具调用的失败按 MCP 约定放在结果里（isError），模型能看到原因并自行调整。
    fn call_tool(
        &self,
        params: &Value,
        control: &dyn Fn(&Value) -> Result<Value, String>,
    ) -> Value {
        let text = |text: String, is_error: bool| json!({"content": [{"type": "text", "text": text}], "isError": is_error});
        let arguments = &params["arguments"];
        let name = params["name"].as_str().unwrap_or_default();
        let session = &arguments["session"];
        let timeout_ms = arguments["timeout_seconds"]
            .as_f64()
            .map(|seconds| (seconds.max(0.0) * 1000.0) as u64);
        let request = match name {
            "terminal_open" => json!({
                "op": "open",
                "cwd": arguments["cwd"],
                "name": arguments["name"].as_str().unwrap_or(&self.client),
            }),
            "terminal_run" => json!({
                "op": "run", "session": session,
                "command": arguments["command"], "timeout_ms": timeout_ms,
            }),
            "terminal_wait" => json!({"op": "wait", "session": session, "timeout_ms": timeout_ms}),
            "terminal_send" => {
                let Some(input) = arguments["text"].as_str() else {
                    return text("Missing argument: text".into(), true);
                };
                let enter = if arguments["enter"] == true { "\r" } else { "" };
                json!({"op": "write", "session": session, "text": format!("{input}{enter}")})
            }
            "terminal_interrupt" => json!({"op": "write", "session": session, "text": "\u{3}"}),
            "terminal_screen" => json!({"op": "screen", "session": session}),
            "terminal_history" => json!({
                "op": "history", "session": session,
                "limit": arguments["limit"].as_u64().unwrap_or(5),
            }),
            "terminal_list" => json!({"op": "list"}),
            "terminal_close" => json!({"op": "close", "session": session}),
            other => return text(format!("Unknown tool: {other}"), true),
        };
        let reply = match control(&request) {
            Ok(reply) => reply,
            Err(error) => return text(error, true),
        };
        if reply["ok"] != true {
            return text(
                reply["error"]
                    .as_str()
                    .unwrap_or("request failed")
                    .to_owned(),
                true,
            );
        }
        let body = match name {
            "terminal_open" => format!(
                "Opened session {}. Pass this id as `session` to the other terminal tools.",
                reply["session"]
            ),
            "terminal_run" | "terminal_wait" => describe_record(&reply),
            "terminal_screen" => reply["text"].as_str().unwrap_or_default().to_owned(),
            "terminal_history" => {
                let records: Vec<_> = reply["records"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|record| describe_record(&json!({"record": record})))
                    .collect();
                if records.is_empty() {
                    "No commands recorded in this session.".to_owned()
                } else {
                    records.join("\n\n")
                }
            }
            "terminal_list" => pretty(&reply["sessions"]),
            _ => "Done.".to_owned(),
        };
        text(body, false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn call(server: &mut Server, name: &str, arguments: Value, reply: Value) -> (Value, Value) {
        let sent = RefCell::new(Value::Null);
        let response = server
            .handle(
                &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                        "params": {"name": name, "arguments": arguments}}),
                &|request| {
                    *sent.borrow_mut() = request.clone();
                    Ok(reply.clone())
                },
            )
            .unwrap();
        (sent.into_inner(), response["result"].clone())
    }

    #[test]
    fn handshake_reports_tools_and_ignores_notifications() {
        let mut server = Server::default();
        let never = |_: &Value| -> Result<Value, String> { panic!("no control call expected") };
        let reply = server
            .handle(
                &json!({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {
                    "protocolVersion": "2025-03-26", "clientInfo": {"name": "claude-code"}}}),
                &never,
            )
            .unwrap();
        assert_eq!(reply["id"], 0);
        assert_eq!(reply["result"]["protocolVersion"], "2025-03-26");
        assert!(reply["result"]["capabilities"]["tools"].is_object());
        assert!(
            server
                .handle(
                    &json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
                    &never
                )
                .is_none()
        );
        let listed = server
            .handle(
                &json!({"jsonrpc": "2.0", "id": "a", "method": "tools/list"}),
                &never,
            )
            .unwrap();
        let tools = listed["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 9);
        for tool in tools {
            assert!(tool["name"].as_str().unwrap().starts_with("terminal_"));
            assert_eq!(tool["inputSchema"]["type"], "object");
            assert!(!tool["description"].as_str().unwrap().is_empty());
        }
        let unknown = server
            .handle(
                &json!({"jsonrpc": "2.0", "id": 2, "method": "resources/list"}),
                &never,
            )
            .unwrap();
        assert_eq!(unknown["error"]["code"], -32601);
    }

    #[test]
    fn open_uses_the_client_name_and_run_is_translated_both_ways() {
        let mut server = Server::default();
        server.handle(
            &json!({"jsonrpc": "2.0", "id": 0, "method": "initialize",
                    "params": {"clientInfo": {"name": "claude-code"}}}),
            &|_| unreachable!(),
        );
        let (sent, result) = call(
            &mut server,
            "terminal_open",
            json!({"cwd": "/work"}),
            json!({"ok": true, "session": 3}),
        );
        assert_eq!(
            sent,
            json!({"op": "open", "cwd": "/work", "name": "claude-code"})
        );
        assert_eq!(result["isError"], false);
        assert!(
            result["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("session 3")
        );

        let (sent, result) = call(
            &mut server,
            "terminal_run",
            json!({"session": 3, "command": "cargo test", "timeout_seconds": 1.5}),
            json!({"ok": true, "timed_out": false, "record": {
                "command": "cargo test", "cwd": "/work", "output": "2 passed",
                "exit_code": 101, "running": false, "duration_ms": 2300,
                "truncated": true, "fullscreen": false}}),
        );
        assert_eq!(
            sent,
            json!({"op": "run", "session": 3, "command": "cargo test", "timeout_ms": 1500})
        );
        assert_eq!(
            result["content"][0]["text"],
            "[exit 101 · 2.3s · /work · output truncated, showing the end]\n$ cargo test\n2 passed"
        );
        // 命令失败不是工具失败：模型需要看到输出。
        assert_eq!(result["isError"], false);
    }

    #[test]
    fn timeouts_send_keys_and_failures_are_reported_as_text() {
        let mut server = Server::default();
        let (_, result) = call(
            &mut server,
            "terminal_run",
            json!({"session": 1, "command": "sleep 9"}),
            json!({"ok": true, "timed_out": true, "record": {
                "command": "sleep 9", "output": "", "running": true, "exit_code": null}}),
        );
        assert_eq!(
            result["content"][0]["text"],
            "[still running (timed out waiting)]\n$ sleep 9\n(no output)"
        );

        let (sent, _) = call(
            &mut server,
            "terminal_send",
            json!({"session": 1, "text": "y", "enter": true}),
            json!({"ok": true}),
        );
        assert_eq!(sent, json!({"op": "write", "session": 1, "text": "y\r"}));
        let (sent, _) = call(
            &mut server,
            "terminal_interrupt",
            json!({"session": 1}),
            json!({"ok": true}),
        );
        assert_eq!(sent["text"], "\u{3}");

        let (_, result) = call(
            &mut server,
            "terminal_send",
            json!({"session": 0, "text": "rm"}),
            json!({"ok": false, "error": "只能读取"}),
        );
        assert_eq!(result["isError"], true);
        assert_eq!(result["content"][0]["text"], "只能读取");

        let response = server
            .handle(
                &json!({"jsonrpc": "2.0", "id": 5, "method": "tools/call",
                        "params": {"name": "terminal_list", "arguments": {}}}),
                &|_| Err("Next Terminal is not running".into()),
            )
            .unwrap();
        assert_eq!(response["result"]["isError"], true);
        let (_, result) = call(
            &mut server,
            "terminal_reboot",
            json!({}),
            json!({"ok": true}),
        );
        assert_eq!(result["isError"], true);
    }
}
