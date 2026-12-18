// MCP JSON-RPC：每行一个请求。错误码按 JSON-RPC：解析失败 -32700、请求无效 -32600、方法不存在 -32601、
// 参数无效 -32602、内部错误 -32603。
use std::panic::{AssertUnwindSafe, catch_unwind};

use serde_json::{Map, Value, json};

use super::status;
use super::{State, now};

pub(super) const URI: &str = "ui://token-rate/status";
const TOOL_NAME: &str = "token_rate";
const STATE_KEY: &str = "com.openai/codex-statusline-state";

// -32602 的消息正文：缺失或类型错误的字段路径。
#[derive(Debug)]
pub(super) struct Invalid(pub String);

pub(super) fn missing(path: &str) -> Invalid {
    Invalid(format!("缺少 {path}"))
}

pub(super) fn wrong(path: &str) -> Invalid {
    Invalid(format!("{path} 类型错误"))
}

pub(super) type Object = Map<String, Value>;

pub(super) fn object<'a>(value: &'a Value, path: &str) -> Result<&'a Object, Invalid> {
    value.as_object().ok_or_else(|| wrong(path))
}

pub(super) fn key<'a>(object: &'a Object, name: &str, path: &str) -> Result<&'a Value, Invalid> {
    object.get(name).ok_or_else(|| missing(path))
}

enum Failure {
    NotFound,
    Invalid(Invalid),
}

impl From<Invalid> for Failure {
    fn from(error: Invalid) -> Self {
        Failure::Invalid(error)
    }
}

fn error(id: Value, code: i32, message: String) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

pub(super) fn handle(state: &mut State, line: &[u8]) -> Option<Value> {
    let Ok(request) = serde_json::from_slice::<Value>(line) else {
        return Some(error(Value::Null, -32700, "Parse error".into()));
    };
    let Some(request) = request.as_object().filter(|r| r.get("method").is_some_and(Value::is_string)) else {
        return Some(error(Value::Null, -32600, "Invalid request".into()));
    };
    // 没有 id 的是通知，不回复。
    let id = request.get("id")?.clone();
    let method = request["method"].as_str().expect("已检查 method");
    let empty = Map::new();
    let params = match request.get("params") {
        None => &empty,
        Some(Value::Object(params)) => params,
        Some(_) => return Some(error(id, -32602, "状态栏参数无效 params 必须是对象".into())),
    };
    // 单个请求的意外错误按 JSON-RPC 内部错误返回，panic 信息由默认 hook 写入 stderr，进程继续服务后续刷新。
    match catch_unwind(AssertUnwindSafe(|| dispatch(state, method, params))) {
        Ok(Ok(result)) => Some(json!({"jsonrpc": "2.0", "id": id, "result": result})),
        Ok(Err(Failure::NotFound)) => Some(error(id, -32601, "Method not found".into())),
        Ok(Err(Failure::Invalid(Invalid(message)))) => Some(error(id, -32602, format!("状态栏参数无效 {message}"))),
        Err(_) => Some(error(id, -32603, "Internal error".into())),
    }
}

fn dispatch(state: &mut State, method: &str, params: &Object) -> Result<Value, Failure> {
    Ok(match method {
        "initialize" => json!({
            "protocolVersion": key(params, "protocolVersion", "protocolVersion")?,
            "capabilities": {"tools": {}, "resources": {}},
            "serverInfo": {"name": "token-rate", "version": "1.0.0"},
        }),
        "ping" => json!({}),
        "tools/list" => json!({"tools": [{
            "name": TOOL_NAME,
            "title": "Codex · Token 速率",
            "description": "本地 Codex 状态栏",
            "inputSchema": {"type": "object", "properties": {}},
            "_meta": {"openai/ui": {"entrypoints": [{"type": "statusline", "resourceUri": URI}]}},
        }]}),
        "tools/call" => {
            if key(params, "name", "name")?.as_str() != Some(TOOL_NAME) {
                return Err(Invalid("未知工具".into()).into());
            }
            json!({"content": [{"type": "text", "text": format!("状态栏资源为 {URI}")}]})
        }
        "resources/list" => {
            json!({"resources": [{"uri": URI, "name": "Token 速率", "mimeType": "application/json"}]})
        }
        "resources/templates/list" => json!({"resourceTemplates": []}),
        "resources/read" => {
            if key(params, "uri", "uri")?.as_str() != Some(URI) {
                return Err(Invalid("未知资源".into()).into());
            }
            let meta = object(key(params, "_meta", "_meta")?, "_meta")?;
            let snapshot = meta.get(STATE_KEY).ok_or_else(|| missing(&format!("_meta.{STATE_KEY}")))?;
            let tree = status::statusline(state, snapshot, now())?;
            json!({"contents": [{"uri": URI, "mimeType": "application/json", "text": tree.to_string()}]})
        }
        _ => return Err(Failure::NotFound),
    })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn call(state: &mut State, request: &Value) -> Option<Value> {
        handle(state, request.to_string().as_bytes())
    }

    fn state() -> State {
        State::new(PathBuf::from("/nonexistent"), PathBuf::from("/nonexistent/settings.json"))
    }

    #[test]
    fn methods() {
        let mut state = state();
        let init = call(
            &mut state,
            &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
                                            "params": {"protocolVersion": "2025-06-18"}}),
        )
        .unwrap();
        assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
        assert_eq!(init["jsonrpc"], "2.0");
        assert_eq!(call(&mut state, &json!({"id": 2, "method": "ping"})).unwrap()["result"], json!({}));
        let tools = call(&mut state, &json!({"id": 3, "method": "tools/list"})).unwrap();
        assert_eq!(tools["result"]["tools"][0]["_meta"]["openai/ui"]["entrypoints"][0]["resourceUri"], URI);
        let called = call(
            &mut state,
            &json!({"id": 4, "method": "tools/call",
                                              "params": {"name": "token_rate", "arguments": {}}}),
        )
        .unwrap();
        assert!(called["result"]["content"][0]["text"].as_str().unwrap().contains(URI));
        let resources = call(&mut state, &json!({"id": 5, "method": "resources/list"})).unwrap();
        assert_eq!(resources["result"]["resources"][0]["uri"], URI);
        let templates = call(&mut state, &json!({"id": 6, "method": "resources/templates/list"})).unwrap();
        assert_eq!(templates["result"], json!({"resourceTemplates": []}));
        assert!(call(&mut state, &json!({"method": "notifications/initialized"})).is_none());
    }

    #[test]
    fn errors() {
        let mut state = state();
        let cases: Vec<(Vec<u8>, Value, i64)> = vec![
            (b"{broken\n".to_vec(), Value::Null, -32700),
            (b"\xff\n".to_vec(), Value::Null, -32700),
            (b"\n".to_vec(), Value::Null, -32700),
            (b"[1]".to_vec(), Value::Null, -32600),
            (br#"{"id": 1}"#.to_vec(), Value::Null, -32600),
            (br#"{"id": 1, "method": 5}"#.to_vec(), Value::Null, -32600),
            (br#"{"id": 2, "method": "missing"}"#.to_vec(), json!(2), -32601),
            (br#"{"id": 3, "method": "tools/call", "params": {"name": "other"}}"#.to_vec(), json!(3), -32602),
            (br#"{"id": 4, "method": "resources/read", "params": {"uri": "ui://other"}}"#.to_vec(), json!(4), -32602),
            (br#"{"id": 5, "method": "resources/read", "params": []}"#.to_vec(), json!(5), -32602),
            (br#"{"id": 6, "method": "resources/read", "params": null}"#.to_vec(), json!(6), -32602),
            (
                br#"{"id": "s", "method": "resources/read", "params": {"uri": "ui://token-rate/status", "_meta": {}}}"#.to_vec(),
                json!("s"),
                -32602,
            ),
            (br#"{"id": null, "method": "initialize", "params": {}}"#.to_vec(), Value::Null, -32602),
        ];
        for (line, id, code) in cases {
            let response = handle(&mut state, &line).unwrap();
            assert_eq!((&response["id"], &response["error"]["code"]), (&id, &code.into()), "{:?}", String::from_utf8_lossy(&line));
        }
        let response = handle(&mut state, br#"{"id": 7, "method": "initialize", "params": {}}"#).unwrap();
        assert_eq!(response["error"]["message"], "状态栏参数无效 缺少 protocolVersion");
        // 快照校验失败：消息带字段路径
        let mut snapshot = crate::codex::snapshot::example();
        snapshot["thread"]["workspace"] = json!({});
        let request = json!({"id": 8, "method": "resources/read", "params": {"uri": URI, "_meta": {STATE_KEY: snapshot}}});
        let response = call(&mut state, &request).unwrap();
        assert_eq!(response["error"], json!({"code": -32602, "message": "状态栏参数无效 缺少 thread.workspace.cwd"}));
    }

    #[test]
    fn unexpected_error_keeps_serving() {
        let mut state = state();
        // 容量为 0 的 LRU 插入时越界 panic，模拟渲染中的意外错误。
        state.rates.sessions = super::super::Lru::new(0);
        let snapshot = crate::codex::snapshot::example();
        let request = json!({"id": 1, "method": "resources/read",
                             "params": {"uri": URI, "_meta": {STATE_KEY: snapshot}}});
        let hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        let first = call(&mut state, &request).unwrap();
        std::panic::set_hook(hook);
        assert_eq!(first["error"]["code"], -32603);
        assert_eq!(call(&mut state, &json!({"id": 2, "method": "ping"})).unwrap()["result"], json!({}));
    }
}
