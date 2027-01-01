//! Exercise the shipped executable over pipes, including reverse requests and cold starts.
use serde_json::{json, Value};
use std::{path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{Child, ChildStdout, Command},
    time::timeout,
};

struct Peer {
    child: Child,
    lines: Lines<BufReader<ChildStdout>>,
}

impl Peer {
    fn spawn(home: &Path, url: &str, mode: &str) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_oxen-harness"))
            .arg(mode)
            .current_dir(home)
            .env("OXEN_HARNESS_DIR", home.join("settings"))
            .env("HOME", home)
            .env("OXEN_BASE_URL", url)
            .env("OXEN_API_KEY", "test-only")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let lines = BufReader::new(child.stdout.take().unwrap()).lines();
        Self { child, lines }
    }
    async fn raw(&mut self, s: &str) {
        self.child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(s.as_bytes())
            .await
            .unwrap();
    }
    async fn send(&mut self, v: Value) {
        self.raw(&format!("{v}\n")).await
    }
    async fn read(&mut self) -> Value {
        let s = timeout(Duration::from_secs(8), self.lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .expect("unexpected EOF");
        serde_json::from_str(&s).unwrap_or_else(|e| panic!("{e} on stdout: {s}"))
    }
    async fn until(&mut self, id: Value) -> Vec<Value> {
        let mut records = vec![];
        loop {
            let msg = self.read().await;
            let done = msg["id"] == id && msg.get("method").is_none();
            records.push(msg);
            if done {
                return records;
            }
        }
    }
    async fn call(&mut self, id: i64, method: &str, params: Value) -> Value {
        self.send(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
            .await;
        let v = self.read().await;
        assert_eq!(v["id"], id, "{v}");
        assert!(v.get("error").is_none(), "{v}");
        v["result"].clone()
    }
    async fn init(&mut self) {
        let res = self
            .call(
                1,
                "initialize",
                json!({"protocolVersion":1,"clientCapabilities":{}}),
            )
            .await;
        assert_eq!(res["protocolVersion"], 1);
        assert_eq!(res["agentCapabilities"]["loadSession"], true);
    }
    async fn new_session(&mut self, path: &Path) -> Value {
        self.init().await;
        let result = self
            .call(2, "session/new", json!({"cwd":path,"mcpServers":[]}))
            .await;
        assert!(result["sessionId"].is_string());
        assert!(result["configOptions"][0]["currentValue"].is_string());
        result["sessionId"].clone()
    }
    async fn prompt(&mut self, id: i64, s: &Value, text: &str) {
        self.send(json!({"jsonrpc":"2.0","id":id,"method":"session/prompt","params":{"sessionId":s,"prompt":[{"type":"text","text":text}]}})).await
    }
    async fn close(mut self) {
        drop(self.child.stdin.take());
        assert!(timeout(Duration::from_secs(6), self.child.wait())
            .await
            .unwrap()
            .unwrap()
            .success())
    }
}

fn model(server: &mut mockito::ServerGuard, delta: Value) -> mockito::Mock {
    let reason = if delta.get("tool_calls").is_some() {
        "tool_calls"
    } else {
        "stop"
    };
    model_with_reason(server, delta, reason)
}

fn model_with_reason(
    server: &mut mockito::ServerGuard,
    delta: Value,
    reason: &str,
) -> mockito::Mock {
    let data = json!({"choices":[{"index":0,"delta":delta,"finish_reason":reason}]});
    server
        .mock("POST", "/chat/completions")
        .with_header("content-type", "text/event-stream")
        .with_body(format!("data: {data}\n\ndata: [DONE]\n\n"))
        .expect(1)
        .create()
}
fn tool(id: &str, name: &str, args: Value) -> Value {
    json!({"index":0,"id":id,"type":"function","function":{"name":name,"arguments":args.to_string()}})
}

#[tokio::test]
async fn acp_framing_streaming_and_cold_replay() {
    let home = tempfile::tempdir().unwrap();
    let mut server = mockito::Server::new_async().await;
    let first = model(&mut server, json!({"content":"hi\u{2028}there"}));
    let second = model(&mut server, json!({"content":"again"}));
    let mut p = Peer::spawn(home.path(), &server.url(), "acp");
    p.raw("bad json\r\n").await;
    assert_eq!(p.read().await["error"]["code"], -32700);
    let sid = p.new_session(home.path()).await;
    p.prompt(3, &sid, "hello").await;
    let events = p.until(json!(3)).await;
    assert_eq!(
        events[0]["params"]["update"]["content"]["text"], "hi\u{2028}there",
        "{events:?}"
    );
    assert_eq!(events.last().unwrap()["result"]["stopReason"], "end_turn");
    first.assert_async().await;
    p.close().await;

    let mut p = Peer::spawn(home.path(), &server.url(), "acp");
    p.init().await;
    let list = p.call(2, "session/list", json!({"cwd":home.path()})).await;
    assert_eq!(list["sessions"][0]["sessionId"], sid);
    p.send(json!({"jsonrpc":"2.0","id":"r","method":"session/load","params":{"sessionId":sid,"cwd":home.path(),"mcpServers":[]}})).await;
    let replay = p.until(json!("r")).await;
    assert_eq!(
        replay[0]["params"]["update"]["sessionUpdate"], "user_message_chunk",
        "{replay:?}"
    );
    assert_eq!(
        replay[1]["params"]["update"]["content"]["text"],
        "hi\u{2028}there"
    );
    assert!(replay.last().unwrap().get("result").is_some());
    p.prompt(4, &sid, "next").await;
    let reply = p.until(json!(4)).await;
    assert_eq!(reply[0]["params"]["update"]["content"]["text"], "again");
    second.assert_async().await;
    p.close().await;
}

#[tokio::test]
async fn cancel_while_awaiting_permission_never_executes_the_next_tool() {
    let home = tempfile::tempdir().unwrap();
    let mut server = mockito::Server::new_async().await;
    let mut later = tool(
        "later",
        "write_file",
        json!({"path":"marker","content":"wrong"}),
    );
    later["index"] = json!(1);
    let ask = model(
        &mut server,
        json!({"tool_calls":[tool("gate","run_shell",json!({"command":"rm -rf marker"})),later]}),
    );
    let mut p = Peer::spawn(home.path(), &server.url(), "acp");
    let sid = p.new_session(home.path()).await;
    p.prompt(3, &sid, "run").await;
    let request = loop {
        let msg = p.read().await;
        if msg["method"] == "session/request_permission" {
            break msg;
        }
        assert_eq!(msg["method"], "session/update", "{msg}");
    };
    assert_eq!(request["params"]["toolCall"]["toolCallId"], "gate");
    p.prompt(4, &sid, "overlap").await;
    assert!(p.read().await.get("error").is_some());
    p.send(json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":sid}}))
        .await;
    let events = p.until(json!(3)).await;
    assert_eq!(
        events.last().unwrap()["result"]["stopReason"],
        "cancelled",
        "{events:?}"
    );
    p.send(json!({"jsonrpc":"2.0","id":request["id"],"result":{"outcome":{"outcome":"selected","optionId":"once"}}})).await;
    p.call(5, "session/list", json!({})).await;
    assert!(!home.path().join("marker").exists());
    ask.assert_async().await;
    p.close().await;
}

#[cfg(unix)]
#[tokio::test]
async fn session_scoped_stdio_mcp_discovery_approval_and_result() {
    let home = tempfile::tempdir().unwrap();
    let mut server = mockito::Server::new_async().await;
    let invoke = model(
        &mut server,
        json!({"tool_calls":[tool("m1","mcp__demo__echo",json!({}))]}),
    );
    let final_msg = model(&mut server, json!({"content":"done"}));
    let mut p = Peer::spawn(home.path(), &server.url(), "acp");
    p.init().await;
    let script = r#"
read -r line
echo '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}}}}'
read -r line
read -r line
echo '{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"echo","inputSchema":{"type":"object"}}]}}'
read -r line
echo '{"jsonrpc":"2.0","id":3,"result":{"content":[{"type":"text","text":"worked"}]}}'
"#;
    let init=p.call(2,"session/new",json!({"cwd":home.path(),"mcpServers":[{"name":"demo","command":"/bin/sh","args":["-c",script],"env":[]}]})).await;
    p.prompt(3, &init["sessionId"], "try tool").await;
    let request = p.read().await;
    assert_eq!(request["method"], "session/request_permission", "{request}");
    p.send(json!({"jsonrpc":"2.0","id":request["id"],"result":{"outcome":{"outcome":"selected","optionId":"once"}}})).await;
    let events = p.until(json!(3)).await;
    assert!(
        events
            .iter()
            .any(|e| e["params"]["update"]["content"][0]["content"]["text"] == "worked"),
        "{events:?}"
    );
    invoke.assert_async().await;
    final_msg.assert_async().await;
    p.close().await;
}

#[tokio::test]
async fn native_admission_precedes_events_and_exactly_one_settlement() {
    let home = tempfile::tempdir().unwrap();
    let mut server = mockito::Server::new_async().await;
    let answer = model(&mut server, json!({"content":"hello"}));
    let mut p = Peer::spawn(home.path(), &server.url(), "rpc");
    p.send(json!({"id":1,"type":"initialize"})).await;
    assert_eq!(p.read().await["data"]["version"], 1);
    p.send(json!({"id":2,"type":"new_session","cwd":home.path()}))
        .await;
    let opened = p.read().await;
    let sid = &opened["data"]["session_id"];
    assert!(sid.is_string(), "{opened}");
    p.send(json!({"id":"p","type":"prompt","session":sid,"prompt":"say hi"}))
        .await;
    let ack = p.read().await;
    assert_eq!(ack["success"], true, "{ack}");
    let mut text = String::new();
    let mut last = 0;
    loop {
        let msg = p.read().await;
        assert_eq!(msg["session"], *sid, "{msg}");
        assert_eq!(msg["run"], ack["data"]["run"]);
        assert!(msg["seq"].as_u64().unwrap() > last);
        last = msg["seq"].as_u64().unwrap();
        if msg["type"] == "run.settled" {
            assert_eq!(msg["stopReason"], "end_turn");
            break;
        }
        if msg["event"]["type"] == "agent.token" {
            text.push_str(msg["event"]["token"].as_str().unwrap())
        }
    }
    assert_eq!(text, "hello");
    p.send(json!({"id":4,"type":"get_state","session":sid}))
        .await;
    assert_eq!(p.read().await["data"]["running"], false);
    answer.assert_async().await;
    p.close().await;
}

#[tokio::test]
async fn bad_frames_wrong_workspace_and_unsupported_content_leave_connection_usable() {
    let home = tempfile::tempdir().unwrap();
    let mut p = Peer::spawn(home.path(), "http://127.0.0.1:1", "acp");
    p.send(json!({"jsonrpc":"2.0","id":1,"method":"session/new","params":{"cwd":home.path()}}))
        .await;
    assert_eq!(p.read().await["error"]["code"], -32002);
    let sid = p.new_session(home.path()).await;
    p.send(json!({"jsonrpc":"2.0","id":"?","method":"unknown"}))
        .await;
    assert_eq!(p.read().await["error"]["code"], -32601);
    p.send(json!({"jsonrpc":"2.0","id":5,"method":"session/prompt","params":{"sessionId":sid,"prompt":[{"type":"image","data":"ignored"}]}})).await;
    assert_eq!(p.read().await["error"]["code"], -32602);
    p.call(6, "session/close", json!({"sessionId":sid})).await;
    let other = tempfile::tempdir().unwrap();
    p.send(json!({"jsonrpc":"2.0","id":7,"method":"session/load","params":{"sessionId":sid,"cwd":other.path(),"mcpServers":[]}})).await;
    let rejected = p.read().await;
    assert!(
        rejected["error"]["message"]
            .as_str()
            .unwrap()
            .contains("workspace"),
        "{rejected}"
    );
    assert_eq!(
        p.call(8, "session/list", json!({})).await["sessions"],
        json!([])
    );
    p.close().await;
}

#[cfg(unix)]
#[tokio::test]
async fn interrupt_a_running_shell_before_the_next_write_then_continue() {
    let home = tempfile::tempdir().unwrap();
    let mut server = mockito::Server::new_async().await;
    let mut next = tool(
        "next",
        "write_file",
        json!({"path":"unexpected","content":"wrong"}),
    );
    next["index"] = json!(1);
    let cmd = "mkfifo wait-here && printf '%01024d\\n' 1 && cat < wait-here";
    let work = model(
        &mut server,
        json!({"tool_calls":[tool("shell","run_shell",json!({"command":cmd})),next]}),
    );
    let after = model(&mut server, json!({"content":"recovered"}));
    let mut p = Peer::spawn(home.path(), &server.url(), "acp");
    let sid = p.new_session(home.path()).await;
    p.prompt(3, &sid, "run").await;
    loop {
        let e = p.read().await;
        if e["method"] == "session/request_permission" {
            p.send(json!({"jsonrpc":"2.0","id":e["id"],"result":{"outcome":{"outcome":"selected","optionId":"once"}}})).await;
        } else if e["params"]["update"]["sessionUpdate"] == "tool_call_update" {
            assert_eq!(e["params"]["update"]["status"], "in_progress", "{e}");
            break;
        } else {
            assert_eq!(e["method"], "session/update", "{e}");
        }
    }
    p.send(json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":sid}}))
        .await;
    assert_eq!(
        p.until(json!(3)).await.last().unwrap()["result"]["stopReason"],
        "cancelled"
    );
    assert!(!home.path().join("unexpected").exists());
    p.prompt(4, &sid, "continue").await;
    let reply = p.until(json!(4)).await;
    assert_eq!(
        reply[0]["params"]["update"]["content"]["text"], "recovered",
        "{reply:?}"
    );
    work.assert_async().await;
    after.assert_async().await;
    p.close().await;
}

#[tokio::test]
async fn parallel_chats_do_not_share_approvals_or_change_defaults() {
    let home = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let mut server = mockito::Server::new_async().await;
    let edit = model(
        &mut server,
        json!({"tool_calls":[tool("w","write_file",json!({"path":"denied","content":"wrong"}))]}),
    );
    let independent = model(&mut server, json!({"content":"independent"}));
    let recovered = model(&mut server, json!({"content":"denied"}));
    let mut p = Peer::spawn(home.path(), &server.url(), "acp");
    let a = p.new_session(home.path()).await;
    let b = p
        .call(
            3,
            "session/new",
            json!({"cwd":other.path(),"mcpServers":[]}),
        )
        .await["sessionId"]
        .clone();
    p.prompt(4, &a, "edit").await;
    let request = p.read().await;
    assert_eq!(request["params"]["sessionId"], a, "{request}");
    p.prompt(5, &b, "another chat").await;
    let reply = p.until(json!(5)).await;
    assert_eq!(reply[0]["params"]["sessionId"], b);
    p.send(json!({"jsonrpc":"2.0","id":request["id"],"result":{"outcome":{"outcome":"selected","optionId":"bypass"}}})).await;
    let reply = p.until(json!(4)).await;
    assert!(
        reply
            .iter()
            .any(|m| m["params"]["update"]["status"] == "failed"),
        "{reply:?}"
    );
    assert!(!home.path().join("denied").exists());
    assert!(!other.path().join("denied").exists());
    for mock in [edit, independent, recovered] {
        mock.assert_async().await;
    }
    assert!(!home.path().join("settings/models.json").exists());
    p.close().await;

    let mut p = Peer::spawn(home.path(), &server.url(), "acp");
    p.init().await;
    p.send(json!({"jsonrpc":"2.0","id":2,"method":"session/load",
        "params":{"sessionId":a,"cwd":home.path(),"mcpServers":[]}}))
        .await;
    let replay = p.until(json!(2)).await;
    let update = replay
        .iter()
        .map(|r| &r["params"]["update"])
        .find(|u| u["sessionUpdate"] == "tool_call_update")
        .unwrap();
    assert_eq!(update["status"], "failed", "{update}");
    p.close().await;
}

#[tokio::test]
async fn native_answers_are_bound_to_the_session_and_run() {
    let home = tempfile::tempdir().unwrap();
    let mut server = mockito::Server::new_async().await;
    let first = model(
        &mut server,
        json!({"tool_calls":[tool("q","ask_user_question",json!({"questions":[{
            "header":"Pick","question":"Which?","multiSelect":false,"options":[{"label":"A","description":"first"},{"label":"B","description":"second"}]
        }]}))]}),
    );
    let finish = model(&mut server, json!({"content":"answered"}));
    let mut p = Peer::spawn(home.path(), &server.url(), "rpc");
    p.send(json!({"id":1,"type":"initialize"})).await;
    assert_eq!(p.read().await["success"], true);
    p.send(json!({"id":2,"type":"new_session","cwd":home.path()}))
        .await;
    let sid = p.read().await["data"]["session_id"].clone();
    p.send(json!({"id":3,"type":"prompt","session":sid,"prompt":"pick"}))
        .await;
    let run = p.read().await["data"]["run"].clone();
    let question = loop {
        let msg = p.read().await;
        assert_ne!(msg["type"], "run.settled", "{msg}");
        if msg["event"]["type"] == "agent.question" {
            break msg["event"]["id"].clone();
        }
    };
    p.send(json!({"id":6, "type":"get_state", "session":sid}))
        .await;
    let snapshot = p.until(json!(6)).await;
    assert_eq!(snapshot.last().unwrap()["data"]["run"], run);
    p.send(json!({"id":7,"type":"interject","session":sid,"text":"also check B"}))
        .await;
    let response = p.until(json!(7)).await;
    assert_eq!(response.last().unwrap()["data"]["accepted"], true);
    for (id, num, ok) in [(4, json!(0), false), (5, run, true)] {
        p.send(
            json!({"type":"answer_question","id":id,"session":sid,"run":num,"request":question,
            "answers":[{"header":"Pick","question":"Which?","selected":["A"]}]}),
        )
        .await;
        let records = p.until(json!(id)).await;
        assert_eq!(records.last().unwrap()["data"]["accepted"], ok);
    }
    let mut delivered = false;
    loop {
        let msg = p.read().await;
        if msg["event"]["type"] == "turn.interjected" {
            assert_eq!(msg["event"]["text"], "also check B");
            delivered = true;
        }
        if msg["type"] == "run.settled" {
            assert!(delivered);
            assert_eq!(msg["text"], "answered");
            break;
        }
    }
    first.assert_async().await;
    finish.assert_async().await;
    p.close().await;
}

#[tokio::test]
async fn a_session_grant_over_acp_stops_the_same_command_asking_again() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("a"), "").unwrap();
    let mut server = mockito::Server::new_async().await;
    let run = |id: &str| json!({"tool_calls":[tool(id,"run_shell",json!({"command":"rm -f a"}))]});
    let first = model(&mut server, run("one"));
    let again = model(&mut server, run("two"));
    let done = model(&mut server, json!({"content":"done"}));
    let mut p = Peer::spawn(home.path(), &server.url(), "acp");
    let sid = p.new_session(home.path()).await;
    p.prompt(3, &sid, "clean up").await;
    let request = loop {
        let msg = p.read().await;
        if msg["method"] == "session/request_permission" {
            break msg;
        }
    };
    let options = request["params"]["options"].as_array().unwrap();
    let ids: Vec<&str> = options
        .iter()
        .filter_map(|o| o["optionId"].as_str())
        .collect();
    assert_eq!(ids.first(), Some(&"once"), "{request}");
    assert_eq!(ids.last(), Some(&"deny"), "{request}");
    assert!(ids.contains(&"session"), "{request}");
    assert!(!ids.contains(&"bypass"), "{request}");
    p.send(json!({"jsonrpc":"2.0","id":request["id"],"result":{"outcome":{"outcome":"selected","optionId":"session"}}})).await;
    let rest = p.until(json!(3)).await;
    assert!(
        rest.iter()
            .all(|m| m["method"] != "session/request_permission"),
        "{rest:?}"
    );
    assert_eq!(rest.last().unwrap()["result"]["stopReason"], "end_turn");
    assert!(!home.path().join("a").exists());
    for mock in [first, again, done] {
        mock.assert_async().await;
    }
    p.close().await;
}

#[tokio::test]
async fn a_native_approval_takes_only_the_decisions_its_request_offers() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("a"), "").unwrap();
    let mut server = mockito::Server::new_async().await;
    let ask = model(
        &mut server,
        json!({"tool_calls":[tool("one","run_shell",json!({"command":"rm -f a"}))]}),
    );
    let done = model(&mut server, json!({"content":"done"}));
    let mut p = Peer::spawn(home.path(), &server.url(), "rpc");
    p.send(json!({"id":1,"type":"initialize"})).await;
    assert_eq!(p.read().await["success"], true);
    p.send(json!({"id":2,"type":"new_session","cwd":home.path()}))
        .await;
    let sid = p.read().await["data"]["session_id"].clone();
    p.send(json!({"id":3,"type":"prompt","session":sid,"prompt":"clean up"}))
        .await;
    let run = p.read().await["data"]["run"].clone();
    let request = loop {
        let msg = p.read().await;
        if msg["event"]["type"] == "agent.approval_request" {
            break msg["event"].clone();
        }
    };
    assert!(
        request["decisions"]
            .as_array()
            .unwrap()
            .contains(&json!("session")),
        "{request}"
    );
    let answer = |id: i64, decision: &str| json!({"type":"answer_approval","id":id,"session":sid,"run":run,"request":request["id"],"decision":decision});
    // Bypass mode is never granted from outside, and a refused answer leaves the request open.
    p.send(answer(4, "bypass")).await;
    let refused = p.until(json!(4)).await;
    assert_eq!(refused.last().unwrap()["success"], false, "{refused:?}");
    p.send(answer(5, "session")).await;
    let accepted = p.until(json!(5)).await;
    assert_eq!(accepted.last().unwrap()["data"]["accepted"], true);
    loop {
        let msg = p.read().await;
        if msg["type"] == "run.settled" {
            assert_eq!(msg["stopReason"], "end_turn", "{msg}");
            break;
        }
    }
    assert!(!home.path().join("a").exists());
    ask.assert_async().await;
    done.assert_async().await;
    p.close().await;
}

#[tokio::test]
async fn a_chat_is_listed_read_and_costed_without_opening_it() {
    let home = tempfile::tempdir().unwrap();
    let mut server = mockito::Server::new_async().await;
    let reply = model(&mut server, json!({"content":"hello back"}));
    let mut p = Peer::spawn(home.path(), &server.url(), "rpc");
    p.send(json!({"id":1,"type":"initialize"})).await;
    let hello = p.read().await;
    assert!(hello["data"]["commands"]
        .as_array()
        .unwrap()
        .contains(&json!("read_session")));
    assert!(hello["data"]["harness"].is_string());
    p.send(json!({"id":2,"type":"new_session","cwd":home.path()}))
        .await;
    let sid = p.read().await["data"]["session_id"].clone();
    p.send(json!({"id":3,"type":"prompt","session":sid,"prompt":"hello"}))
        .await;
    loop {
        let msg = p.read().await;
        if msg["type"] == "run.settled" {
            assert!(msg["usage"].is_array(), "{msg}");
            break;
        }
    }
    reply.assert_async().await;
    p.close().await;

    // A second process, which never opens the chat.
    let mut p = Peer::spawn(home.path(), &server.url(), "rpc");
    p.send(json!({"id":1,"type":"initialize"})).await;
    p.read().await;
    p.send(json!({"id":2,"type":"list_sessions","cwd":home.path()}))
        .await;
    let listed = p.read().await["data"]["sessions"][0].clone();
    assert_eq!(listed["sessionId"], sid);
    let updated = listed["updatedAt"].as_str().unwrap();
    assert!(updated.len() == 20 && updated.ends_with('Z'), "{listed}");
    assert!(listed["_meta"]["oxen"]["messageCount"].as_i64().unwrap() >= 2);

    p.send(json!({"id":3,"type":"read_session","session":sid}))
        .await;
    let read = p.read().await;
    let entries = read["data"]["entries"].as_array().unwrap();
    let said: Vec<(&str, &str)> = entries
        .iter()
        .filter(|e| e["synthetic"] == false)
        .filter_map(|e| {
            Some((
                e["message"]["role"].as_str()?,
                e["message"]["content"].as_str()?,
            ))
        })
        .filter(|(role, _)| *role != "system")
        .collect();
    assert_eq!(
        said,
        [("user", "hello"), ("assistant", "hello back")],
        "{read}"
    );
    let last = entries.last().unwrap()["seq"].clone();
    p.send(json!({"id":4,"type":"read_session","session":sid,"after":last}))
        .await;
    assert_eq!(p.read().await["data"]["entries"], json!([]));

    p.send(json!({"id":5,"type":"get_usage","session":sid}))
        .await;
    let usage = p.read().await;
    assert!(usage["data"]["usage"].is_array(), "{usage}");
    p.send(json!({"id":6,"type":"read_session","session":"no-such-chat"}))
        .await;
    assert_eq!(p.read().await["success"], false);
    // Reading opened nothing, so there is nothing to prompt.
    p.send(json!({"id":7,"type":"prompt","session":sid,"prompt":"again"}))
        .await;
    assert_eq!(p.read().await["success"], false);
    p.close().await;
}

#[tokio::test]
async fn an_acp_prompt_can_carry_an_image() {
    let home = tempfile::tempdir().unwrap();
    let mut server = mockito::Server::new_async().await;
    let reply = model(&mut server, json!({"content":"a dot"}));
    let mut p = Peer::spawn(home.path(), &server.url(), "acp");
    let sid = p.new_session(home.path()).await;
    let png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";
    // Text that only claims to be an image is refused before any model call.
    p.send(json!({"jsonrpc":"2.0","id":3,"method":"session/prompt","params":{"sessionId":sid,"prompt":[
        {"type":"text","text":"what is this?"},{"type":"image","mimeType":"image/png","data":"aGVsbG8="}]}}))
        .await;
    assert_eq!(p.read().await["error"]["code"], -32602);
    // A picture needs no words with it.
    p.send(
        json!({"jsonrpc":"2.0","id":4,"method":"session/prompt","params":{"sessionId":sid,"prompt":[
        {"type":"image","mimeType":"image/png","data":png}]}}),
    )
    .await;
    let events = p.until(json!(4)).await;
    let done = events.last().unwrap();
    assert_eq!(done["result"]["stopReason"], "end_turn", "{events:?}");
    assert!(
        done["result"]["_meta"]["oxen"]["usage"].is_array(),
        "{done}"
    );
    reply.assert_async().await;
    p.close().await;
}

#[tokio::test]
async fn truncated_reply_reports_output_limit_then_resets_on_next_turn() {
    let home = tempfile::tempdir().unwrap();
    let mut server = mockito::Server::new_async().await;
    let partial = model_with_reason(&mut server, json!({"content":"partial"}), "length");
    let normal = model(&mut server, json!({"content":"finished"}));
    let mut p = Peer::spawn(home.path(), &server.url(), "acp");
    let sid = p.new_session(home.path()).await;
    for (id, reason) in [(3, "max_tokens"), (4, "end_turn")] {
        p.prompt(id, &sid, "continue").await;
        let reply = p.until(json!(id)).await;
        assert_eq!(
            reply.last().unwrap()["result"]["stopReason"],
            reason,
            "{reply:?}"
        );
    }
    partial.assert_async().await;
    normal.assert_async().await;
    p.close().await;
}

#[tokio::test]
async fn disconnect_while_waiting_for_permission_never_runs_the_action() {
    let home = tempfile::tempdir().unwrap();
    let mut server = mockito::Server::new_async().await;
    let ask = model(
        &mut server,
        json!({"tool_calls":[tool("w","write_file",json!({"path":"never","content":"wrong"}))]}),
    );
    let mut p = Peer::spawn(home.path(), &server.url(), "acp");
    let sid = p.new_session(home.path()).await;
    p.prompt(3, &sid, "write").await;
    assert_eq!(p.read().await["method"], "session/request_permission");
    p.close().await;
    ask.assert_async().await;
    assert!(!home.path().join("never").exists());
}

#[tokio::test]
async fn model_choice_stays_with_the_chat_only() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("settings/models.json");
    let config = json!({"selected":"first","custom":[{"id":"second","name":"Second"}]}).to_string();
    std::fs::create_dir(path.parent().unwrap()).unwrap();
    std::fs::write(&path, &config).unwrap();
    let mut p = Peer::spawn(home.path(), "http://127.0.0.1:1", "acp");
    let sid = p.new_session(home.path()).await;
    let changed = p
        .call(
            3,
            "session/set_config_option",
            json!({"sessionId":sid,"configId":"model","value":"second"}),
        )
        .await;
    assert_eq!(changed["configOptions"][0]["currentValue"], "second");
    p.call(4, "session/close", json!({"sessionId":sid})).await;
    let fresh = p
        .call(5, "session/new", json!({"cwd":home.path(),"mcpServers":[]}))
        .await;
    assert_eq!(fresh["configOptions"][0]["currentValue"], "first");
    let old = p
        .call(
            6,
            "session/load",
            json!({"sessionId":sid,"cwd":home.path(),"mcpServers":[]}),
        )
        .await;
    assert_eq!(old["configOptions"][0]["currentValue"], "second");
    p.close().await;
    assert_eq!(std::fs::read_to_string(path).unwrap(), config);
}

#[tokio::test]
async fn stdio_refuses_unapplied_cli_overrides() {
    let home = tempfile::tempdir().unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_oxen-harness"))
        .args(["--yolo", "acp"])
        .env("OXEN_HARNESS_DIR", home.path())
        .env("HOME", home.path())
        .stdin(Stdio::null())
        .output()
        .await
        .unwrap();
    assert!(!result.status.success());
    assert!(result.stdout.is_empty());
    assert!(String::from_utf8_lossy(&result.stderr).contains("--model"));
}

#[tokio::test]
async fn rejected_model_request_settles_then_allows_a_new_prompt() {
    let home = tempfile::tempdir().unwrap();
    let mut server = mockito::Server::new_async().await;
    let denied = server
        .mock("POST", "/chat/completions")
        .with_status(401)
        .with_body(r#"{"error":{"message":"Invalid API key"},"diagnostics":"private-body"}"#)
        .expect(1)
        .create();
    let after = model(&mut server, json!({"content":"ok"}));
    let mut p = Peer::spawn(home.path(), &server.url(), "rpc");
    p.send(json!({"id":1, "type":"initialize"})).await;
    assert_eq!(p.read().await["success"], true);
    p.send(json!({"id":2,"type":"new_session","cwd":home.path()}))
        .await;
    let sid = p.read().await["data"]["session_id"].clone();
    for (id, reason) in [(3, "error"), (4, "end_turn")] {
        p.send(json!({"id":id,"type":"prompt","session":sid,"prompt":"hello"}))
            .await;
        let ack = p.read().await;
        assert_eq!(ack["success"], true, "{ack}");
        loop {
            let msg = p.read().await;
            assert!(!msg.to_string().contains("private-body"), "{msg}");
            assert_eq!(msg["run"], ack["data"]["run"]);
            if msg["type"] == "run.settled" {
                assert_eq!(msg["stopReason"], reason, "{msg}");
                assert_eq!(msg["error"].is_string(), reason == "error");
                break;
            }
        }
    }
    denied.assert_async().await;
    after.assert_async().await;
    p.close().await;
}
