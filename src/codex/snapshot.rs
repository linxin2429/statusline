// 状态栏快照：按 codex-cli 的 statusline.d.ts 校验 `StatuslineState`，转换为 Claude stdin 结构的 `StatusJson`
// 和 widget 直接使用的 `Codex` 数据。d.ts 中带 `?` 的字段可以缺省，类型为 `T | null` 的字段可以缺省或为 null；
// 字符串字面量联合（如 RunState）只校验是字符串，新版 Codex 增加的取值照常显示。
use serde_json::{Map, Value, json};

use super::mcp::{Invalid, missing, wrong};
use crate::claude::context::{Codex, CodexLimit, CodexRate, CodexTokens};
use crate::claude::status::{StatusJson, parse_status};

/// 校验后的快照中渲染用到的字段
#[derive(Debug)]
pub(super) struct Snapshot<'a> {
    raw: &'a Value,
    pub(super) cli_version: &'a str,
    pub(super) thread_id: &'a str,
    thread_name: Option<&'a str>,
    pub(super) run_state: &'a str,
    model_id: Option<&'a str>,
    model_name: &'a str,
    reasoning_level: Option<&'a str>,
    service_tier: Option<&'a str>,
    cwd: &'a str,
    context_window_size: Option<f64>,
    context_used_tokens: Option<f64>,
    context_used_percentage: Option<f64>,
    tokens: Option<CodexTokens>,
    total_cost_usd: Option<f64>,
    permissions: Option<&'a str>,
    limits: Vec<CodexLimit>,
}

/// 已确认是对象的快照节点；`path` 是相对快照根的字段路径，根为空串
struct Obj<'a> {
    map: &'a Map<String, Value>,
    path: String,
}

impl<'a> Obj<'a> {
    fn new(value: &'a Value, path: String) -> Result<Self, Invalid> {
        match value.as_object() {
            Some(map) => Ok(Obj { map, path }),
            None => Err(wrong(if path.is_empty() { "state" } else { &path })),
        }
    }

    fn path(&self, key: &str) -> String {
        if self.path.is_empty() { key.to_owned() } else { format!("{}.{key}", self.path) }
    }

    fn required(&self, key: &str) -> Result<&'a Value, Invalid> {
        self.map.get(key).ok_or_else(|| missing(&self.path(key)))
    }

    /// `key?: T`：可以缺省，存在时必须是 T
    fn optional(&self, key: &str) -> Option<&'a Value> {
        self.map.get(key)
    }

    /// `key: T | null`：可以缺省或为 null
    fn nullable(&self, key: &str) -> Option<&'a Value> {
        self.map.get(key).filter(|v| !v.is_null())
    }

    fn typed<T>(&self, key: &str, value: &'a Value, cast: fn(&'a Value) -> Option<T>) -> Result<T, Invalid> {
        cast(value).ok_or_else(|| wrong(&self.path(key)))
    }

    fn maybe<T>(&self, key: &str, value: Option<&'a Value>, cast: fn(&'a Value) -> Option<T>) -> Result<Option<T>, Invalid> {
        value.map(|v| self.typed(key, v, cast)).transpose()
    }

    fn string(&self, key: &str) -> Result<&'a str, Invalid> {
        self.typed(key, self.required(key)?, Value::as_str)
    }

    fn optional_string(&self, key: &str) -> Result<Option<&'a str>, Invalid> {
        self.maybe(key, self.optional(key), Value::as_str)
    }

    fn nullable_string(&self, key: &str) -> Result<Option<&'a str>, Invalid> {
        self.maybe(key, self.nullable(key), Value::as_str)
    }

    fn number(&self, key: &str) -> Result<f64, Invalid> {
        self.typed(key, self.required(key)?, Value::as_f64)
    }

    fn optional_number(&self, key: &str) -> Result<Option<f64>, Invalid> {
        self.maybe(key, self.optional(key), Value::as_f64)
    }

    fn nullable_number(&self, key: &str) -> Result<Option<f64>, Invalid> {
        self.maybe(key, self.nullable(key), Value::as_f64)
    }

    fn object(&self, key: &str) -> Result<Obj<'a>, Invalid> {
        Obj::new(self.required(key)?, self.path(key))
    }

    fn optional_object(&self, key: &str) -> Result<Option<Obj<'a>>, Invalid> {
        self.optional(key).map(|v| Obj::new(v, self.path(key))).transpose()
    }

    fn nullable_object(&self, key: &str) -> Result<Option<Obj<'a>>, Invalid> {
        self.nullable(key).map(|v| Obj::new(v, self.path(key))).transpose()
    }

    /// 数组的各项与其路径 `<路径>[i]`
    fn array(&self, key: &str) -> Result<impl Iterator<Item = (&'a Value, String)>, Invalid> {
        let path = self.path(key);
        let items = self.typed(key, self.required(key)?, Value::as_array)?;
        Ok(items.iter().enumerate().map(move |(i, item)| (item, format!("{path}[{i}]"))))
    }
}

impl<'a> Snapshot<'a> {
    pub(super) fn parse(raw: &'a Value) -> Result<Self, Invalid> {
        let root = Obj::new(raw, String::new())?;

        let account = root.object("account")?;
        let mut limits = Vec::new();
        for (item, path) in account.array("rate_limits")? {
            let snapshot = Obj::new(item, path)?;
            let limit_id = snapshot.string("limit_id")?;
            snapshot.nullable_string("limit_name")?;
            for key in ["primary_limit", "secondary_limit"] {
                if let Some(window) = snapshot.nullable_object(key)? {
                    limits.push(CodexLimit {
                        limit_id: limit_id.to_owned(),
                        used_percent: window.number("used_percent")?,
                        window_minutes: window.nullable_number("window_minutes")?,
                        resets_at: window.nullable_number("resets_at")?,
                    });
                }
            }
        }
        if let Some(workspace) = account.optional_object("workspace")? {
            workspace.string("headline")?;
        }

        let app = root.object("app")?;
        let cli_version = app.string("cli_version")?;
        app.string("display_mode")?;

        let config = root.object("config")?;
        for (item, path) in config.array("statusline_items")? {
            item.as_str().ok_or_else(|| wrong(&path))?;
        }
        config.optional_string("profile")?;

        let thread = root.object("thread")?;
        let thread_id = thread.string("id")?;
        let thread_name = thread.nullable_string("name")?;
        let run_state = thread.object("agent")?.string("state")?;

        let model = thread.object("model")?;
        model.optional_string("access_program")?;
        let model_name = model.string("display_name")?;
        let model_id = model.optional_string("id")?;
        model.string("provider")?;
        let reasoning_level = model.optional_string("reasoning_level")?;
        model.optional_string("service_tier")?;
        let service_tier = model.optional_string("service_tier_display_name")?;

        let cwd = thread.object("workspace")?.string("cwd")?;

        let usage = thread.object("usage")?;
        let context = usage.object("context")?;
        let context_window_size = context.optional_number("context_window_size")?;
        let context_used_tokens = context.optional_number("used_tokens")?;
        let context_used_percentage = context.optional_number("used_percentage")?;
        let tokens = match usage.optional_object("total")? {
            None => None,
            Some(total) => {
                let tokens = CodexTokens {
                    total_input: total.number("total_input_tokens")?,
                    cache_read_input: total.number("cache_read_input_tokens")?,
                    cache_write_input: total.number("cache_write_input_tokens")?,
                    output: total.number("output_tokens")?,
                };
                total.number("other_input_tokens")?;
                Some(tokens)
            }
        };
        let total_cost_usd = match usage.optional_object("cost")? {
            None => None,
            Some(cost) => {
                cost.optional_number("total_credits")?;
                cost.optional_number("total_cost_usd")?
            }
        };

        if let Some(approval) = thread.optional_object("approval")? {
            approval.string("policy")?;
            approval.string("reviewer")?;
        }
        let permissions = match thread.optional_object("permissions")? {
            None => None,
            Some(permissions) => Some(parse_permissions(&permissions)?),
        };

        Ok(Snapshot {
            raw,
            cli_version,
            thread_id,
            thread_name,
            run_state,
            model_id,
            model_name,
            reasoning_level,
            service_tier,
            cwd,
            context_window_size,
            context_used_tokens,
            context_used_percentage,
            tokens,
            total_cost_usd,
            permissions,
            limits,
        })
    }

    /// Claude stdin 结构的状态 JSON，经 `parse_status` 校验。原始快照放在顶层 `codex` 键，custom-command 原样收到
    pub(super) fn status_json(&self) -> StatusJson {
        let mut model = Map::new();
        if let Some(id) = self.model_id {
            model.insert("id".into(), id.into());
        }
        model.insert("display_name".into(), self.model_name.into());

        let mut context = Map::new();
        let mut put = |key: &str, value: Option<f64>| {
            if let Some(value) = value {
                context.insert(key.into(), value.into());
            }
        };
        put("context_window_size", self.context_window_size);
        put("used_percentage", self.context_used_percentage);
        put("remaining_percentage", self.context_used_percentage.map(|used| 100.0 - used));
        put("total_input_tokens", self.tokens.map(|t| t.total_input));
        put("total_output_tokens", self.tokens.map(|t| t.output));
        // context widget 把数字形式的 current_usage 当作当前上下文长度
        put("current_usage", self.context_used_tokens);

        let mut root = Map::new();
        root.insert("session_id".into(), self.thread_id.into());
        root.insert("cwd".into(), self.cwd.into());
        root.insert("workspace".into(), json!({"current_dir": self.cwd}));
        root.insert("model".into(), Value::Object(model));
        root.insert("version".into(), self.cli_version.into());
        if let Some(level) = self.reasoning_level {
            root.insert("effort".into(), json!({"level": level}));
        }
        if let Some(cost) = self.total_cost_usd {
            root.insert("cost".into(), json!({"total_cost_usd": cost}));
        }
        root.insert("context_window".into(), Value::Object(context));
        root.insert("codex".into(), self.raw.clone());
        parse_status(&Value::Object(root)).expect("快照转换出的字段都是字符串和有限数字，符合 Claude stdin 的格式")
    }

    pub(super) fn codex(&self, rate: Result<Option<CodexRate>, String>) -> Codex {
        Codex {
            run_state: self.run_state.to_owned(),
            rate,
            thread_name: self.thread_name.map(str::to_owned),
            service_tier: self.service_tier.map(str::to_owned),
            permissions: self.permissions.map(str::to_owned),
            tokens: self.tokens,
            limits: self.limits.clone(),
        }
    }
}

/// `Permissions`：公共字段与按 `type` 区分的变体字段，返回 `display_name`
fn parse_permissions<'a>(permissions: &Obj<'a>) -> Result<&'a str, Invalid> {
    let display_name = permissions.string("display_name")?;
    permissions.optional_string("profile_id")?;
    match permissions.string("type")? {
        "managed" => {
            permissions.object("file_system")?.string("type")?;
            permissions.string("network")?;
        }
        "external" => {
            permissions.string("network")?;
        }
        _ => {}
    }
    Ok(display_name)
}

/// 测试用的完整快照：d.ts 中的全部字段都有值
#[cfg(test)]
pub(super) fn example() -> Value {
    serde_json::json!({
        "account": {
            "rate_limits": [
                {"limit_id": "codex", "limit_name": null,
                 "primary_limit": {"used_percent": 12.5, "window_minutes": 300, "resets_at": 1_800_000_000},
                 "secondary_limit": {"used_percent": 40, "window_minutes": 10080, "resets_at": null}},
                {"limit_id": "other", "limit_name": "Other", "primary_limit": null, "secondary_limit": {"used_percent": 101}},
            ],
            "workspace": {"headline": "Team"},
        },
        "app": {"cli_version": "0.177.4", "display_mode": "standard"},
        "config": {"statusline_items": ["model-with-reasoning", "used-tokens"], "profile": "work"},
        "thread": {
            "id": "t1",
            "name": "修复登录",
            "agent": {"state": "ready"},
            "model": {"access_program": "standard", "display_name": "GPT-5.4", "id": "gpt-5.4", "provider": "openai",
                      "reasoning_level": "high", "service_tier": "priority", "service_tier_display_name": "Fast"},
            "workspace": {"cwd": "/work/project"},
            "usage": {
                "context": {"context_window_size": 258_400, "used_tokens": 64_600, "used_percentage": 25},
                "total": {"total_input_tokens": 1200, "cache_read_input_tokens": 200, "cache_write_input_tokens": 50,
                          "other_input_tokens": 0, "output_tokens": 34},
                "cost": {"total_cost_usd": 0.42, "total_credits": 3},
            },
            "approval": {"policy": "on-request", "reviewer": "user"},
            "permissions": {"display_name": "Workspace write", "profile_id": "default", "type": "managed",
                            "file_system": {"type": "restricted"}, "network": "restricted"},
        },
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::claude::status::{CurrentUsage, ModelField, Normalized};

    fn parse(value: &Value) -> Result<Snapshot<'_>, String> {
        Snapshot::parse(value).map_err(|Invalid(message)| message)
    }

    // 已有的字段（含数组元素）原地替换，否则加到父对象中
    fn set(pointer: &str, new: Value) -> Value {
        let mut value = example();
        match value.pointer_mut(pointer) {
            Some(slot) => *slot = new,
            None => {
                let (parent, key) = pointer.rsplit_once('/').unwrap();
                value.pointer_mut(parent).and_then(Value::as_object_mut).unwrap().insert(key.into(), new);
            }
        }
        value
    }

    // custom-command 收到的 JSON：规范化后的声明字段与未声明的顶层键
    fn command_input(data: &StatusJson) -> Value {
        fn object(fields: &[(&str, Normalized)]) -> Map<String, Value> {
            let value = |n: &Normalized| match n {
                Normalized::Value(v) => v.clone(),
                Normalized::Object(children) => Value::Object(object(children)),
            };
            fields.iter().map(|(key, n)| ((*key).to_owned(), value(n))).collect()
        }
        let mut root = object(&data.normalized);
        root.extend(data.extra.iter().cloned());
        Value::Object(root)
    }

    fn remove(pointer: &str) -> Value {
        let mut value = example();
        let (parent, key) = pointer.rsplit_once('/').unwrap();
        value.pointer_mut(parent).and_then(Value::as_object_mut).unwrap().remove(key).unwrap();
        value
    }

    // 只有必需字段的快照
    fn minimal() -> Value {
        json!({
            "account": {"rate_limits": []},
            "app": {"cli_version": "0.177.4", "display_mode": "raw"},
            "config": {"statusline_items": []},
            "thread": {"id": "t1", "agent": {"state": "starting"},
                       "model": {"display_name": "GPT-5.4", "provider": "openai"},
                       "workspace": {"cwd": "/w"}, "usage": {"context": {}}},
        })
    }

    #[test]
    fn required_fields() {
        let required = [
            "/account",
            "/account/rate_limits",
            "/account/rate_limits/0/limit_id",
            "/account/rate_limits/0/primary_limit/used_percent",
            "/account/workspace/headline",
            "/app",
            "/app/cli_version",
            "/app/display_mode",
            "/config",
            "/config/statusline_items",
            "/thread",
            "/thread/id",
            "/thread/agent",
            "/thread/agent/state",
            "/thread/model",
            "/thread/model/display_name",
            "/thread/model/provider",
            "/thread/workspace",
            "/thread/workspace/cwd",
            "/thread/usage",
            "/thread/usage/context",
            "/thread/usage/total/total_input_tokens",
            "/thread/usage/total/cache_read_input_tokens",
            "/thread/usage/total/cache_write_input_tokens",
            "/thread/usage/total/other_input_tokens",
            "/thread/usage/total/output_tokens",
            "/thread/approval/policy",
            "/thread/approval/reviewer",
            "/thread/permissions/display_name",
            "/thread/permissions/type",
            "/thread/permissions/file_system",
            "/thread/permissions/file_system/type",
            "/thread/permissions/network",
        ];
        for pointer in required {
            let path = pointer[1..].replace("/0/", "[0].").replace('/', ".");
            assert_eq!(parse(&remove(pointer)).unwrap_err(), format!("缺少 {path}"), "{pointer}");
        }
        // external 也要求 network，disabled 没有变体字段
        let external = json!({"display_name": "External", "type": "external"});
        assert_eq!(parse(&set("/thread/permissions", external)).unwrap_err(), "缺少 thread.permissions.network");
        let disabled = json!({"display_name": "Full access", "type": "disabled"});
        assert!(parse(&set("/thread/permissions", disabled)).is_ok());
        // 未知的类型只校验公共字段
        assert!(parse(&set("/thread/permissions", json!({"display_name": "X", "type": "future"}))).is_ok());
    }

    #[test]
    fn wrong_types() {
        let cases = [
            ("/account", json!([]), "account"),
            ("/account/rate_limits", json!({}), "account.rate_limits"),
            ("/account/rate_limits/1", json!("codex"), "account.rate_limits[1]"),
            ("/account/rate_limits/1/limit_name", json!(1), "account.rate_limits[1].limit_name"),
            ("/account/rate_limits/0/primary_limit", json!(5), "account.rate_limits[0].primary_limit"),
            ("/account/rate_limits/0/primary_limit/used_percent", json!("12"), "account.rate_limits[0].primary_limit.used_percent"),
            ("/account/rate_limits/0/secondary_limit/window_minutes", json!("w"), "account.rate_limits[0].secondary_limit.window_minutes"),
            ("/account/workspace", Value::Null, "account.workspace"),
            ("/app/cli_version", json!(177), "app.cli_version"),
            ("/config/statusline_items", json!("model"), "config.statusline_items"),
            ("/config/statusline_items/1", json!(5), "config.statusline_items[1]"),
            ("/config/profile", Value::Null, "config.profile"),
            ("/thread/id", json!(1), "thread.id"),
            ("/thread/name", json!(false), "thread.name"),
            ("/thread/agent/state", json!(["ready"]), "thread.agent.state"),
            ("/thread/model", json!("GPT"), "thread.model"),
            ("/thread/model/reasoning_level", Value::Null, "thread.model.reasoning_level"),
            ("/thread/model/service_tier_display_name", json!(true), "thread.model.service_tier_display_name"),
            ("/thread/workspace/cwd", json!(1), "thread.workspace.cwd"),
            ("/thread/usage/context/used_percentage", json!("50"), "thread.usage.context.used_percentage"),
            ("/thread/usage/context/context_window_size", Value::Null, "thread.usage.context.context_window_size"),
            ("/thread/usage/total", Value::Null, "thread.usage.total"),
            ("/thread/usage/total/output_tokens", json!(true), "thread.usage.total.output_tokens"),
            ("/thread/usage/cost/total_cost_usd", json!("0.4"), "thread.usage.cost.total_cost_usd"),
            ("/thread/permissions", Value::Null, "thread.permissions"),
            ("/thread/permissions/display_name", json!(1), "thread.permissions.display_name"),
        ];
        for (pointer, value, path) in cases {
            assert_eq!(parse(&set(pointer, value)).unwrap_err(), format!("{path} 类型错误"), "{pointer}");
        }
        assert_eq!(parse(&json!([])).unwrap_err(), "state 类型错误");
        assert_eq!(parse(&json!({})).unwrap_err(), "缺少 account");
    }

    #[test]
    fn optional_fields() {
        let snapshot = minimal();
        let parsed = parse(&snapshot).unwrap();
        assert_eq!((parsed.thread_name, parsed.model_id, parsed.reasoning_level, parsed.service_tier), (None, None, None, None));
        assert_eq!((parsed.tokens, parsed.total_cost_usd, parsed.permissions), (None, None, None));
        assert!(parsed.limits.is_empty());
        // 可为 null 的字段取 null 与缺省相同
        let mut nulls = example();
        nulls["thread"]["name"] = Value::Null;
        nulls["account"]["rate_limits"][0]["primary_limit"] = Value::Null;
        nulls["account"]["rate_limits"][0]["secondary_limit"]["window_minutes"] = Value::Null;
        let parsed = parse(&nulls).unwrap();
        assert_eq!(parsed.thread_name, None);
        assert_eq!(
            parsed.limits.iter().map(|l| (l.limit_id.as_str(), l.window_minutes)).collect::<Vec<_>>(),
            [("codex", None), ("other", None)]
        );
        // 未知字段和未知的字面量取值照常接受
        let mut extra = example();
        extra["thread"]["agent"]["state"] = json!("compacting");
        extra["thread"]["future"] = json!({"x": 1});
        assert_eq!(parse(&extra).unwrap().run_state, "compacting");
    }

    #[test]
    fn snapshot_from_codex_tui() {
        // codex-cli 0.177.4 的 TUI 刚启动时发出的快照：可选字段缺省，可为 null 的 name 为 null
        let snapshot = json!({
            "account": {"rate_limits": []},
            "app": {"cli_version": "0.177.4", "display_mode": "standard"},
            "config": {"statusline_items": ["model-with-reasoning", "current-dir", "thread-name"]},
            "thread": {"id": "01a27797-02e5-74c0-b5fe-1e57aaf291eb", "name": null, "agent": {"state": "ready"},
                       "model": {"display_name": "gpt-5.4", "id": "gpt-5.4", "provider": "localtest", "service_tier": "normal"},
                       "workspace": {"cwd": "/tmp/project"}, "usage": {"context": {}},
                       "approval": {"policy": "on-request", "reviewer": "user"},
                       "permissions": {"display_name": "Workspace", "profile_id": ":workspace", "type": "managed",
                                       "file_system": {"type": "restricted"}, "network": "restricted"}},
        });
        let parsed = parse(&snapshot).unwrap();
        assert_eq!((parsed.thread_name, parsed.permissions, parsed.service_tier), (None, Some("Workspace"), None));
    }

    #[test]
    fn status_json_mapping() {
        let snapshot = example();
        let data = parse(&snapshot).unwrap().status_json();
        assert_eq!(data.session_id.as_deref(), Some("t1"));
        assert_eq!(data.cwd.as_deref(), Some("/work/project"));
        assert_eq!(data.workspace.as_ref().unwrap().current_dir.as_deref(), Some("/work/project"));
        assert_eq!(data.model, Some(ModelField::Info { id: Some("gpt-5.4".into()), display_name: Some("GPT-5.4".into()) }));
        assert_eq!(data.version.as_deref(), Some("0.177.4"));
        assert_eq!(data.effort.as_ref().unwrap().as_ref().unwrap().level, Some(Some("high".into())));
        assert_eq!(data.cost.as_ref().unwrap().total_cost_usd, Some(0.42));
        assert_eq!(data.transcript_path, None);
        let cw = data.context_window.as_ref().unwrap().as_ref().unwrap();
        assert_eq!(cw.context_window_size, Some(Some(258_400.0)));
        assert_eq!((cw.used_percentage, cw.remaining_percentage), (Some(Some(25.0)), Some(Some(75.0))));
        assert_eq!((cw.total_input_tokens, cw.total_output_tokens), (Some(Some(1200.0)), Some(Some(34.0))));
        assert_eq!(cw.current_usage, Some(Some(CurrentUsage::Number(64_600.0))));
        // custom-command 收到的 JSON：原始快照在顶层 codex 键
        assert_eq!(
            command_input(&data),
            json!({
                "session_id": "t1", "cwd": "/work/project", "model": {"id": "gpt-5.4", "display_name": "GPT-5.4"},
                "workspace": {"current_dir": "/work/project"}, "version": "0.177.4", "effort": {"level": "high"},
                "cost": {"total_cost_usd": 0.42},
                "context_window": {"context_window_size": 258_400, "total_input_tokens": 1200, "total_output_tokens": 34,
                                   "current_usage": 64_600, "used_percentage": 25, "remaining_percentage": 75},
                "codex": snapshot,
            })
        );
        // 只有必需字段时：没有 effort、cost，context_window 为空对象
        let minimal = minimal();
        let data = parse(&minimal).unwrap().status_json();
        assert_eq!((data.effort.is_none(), data.cost.is_none()), (true, true));
        assert_eq!(data.model, Some(ModelField::Info { id: None, display_name: Some("GPT-5.4".into()) }));
        assert_eq!(data.context_window, Some(Some(Default::default())));
    }

    #[test]
    fn codex_data() {
        let snapshot = example();
        let rate = Ok(Some(CodexRate { tokens_per_sec: 20.0, live: false }));
        let codex = parse(&snapshot).unwrap().codex(rate.clone());
        assert_eq!(
            codex,
            Codex {
                run_state: "ready".into(),
                rate,
                thread_name: Some("修复登录".into()),
                service_tier: Some("Fast".into()),
                permissions: Some("Workspace write".into()),
                tokens: Some(CodexTokens { total_input: 1200.0, cache_read_input: 200.0, cache_write_input: 50.0, output: 34.0 }),
                limits: vec![
                    CodexLimit { limit_id: "codex".into(), window_minutes: Some(300.0), used_percent: 12.5, resets_at: Some(1.8e9) },
                    CodexLimit { limit_id: "codex".into(), window_minutes: Some(10080.0), used_percent: 40.0, resets_at: None },
                    CodexLimit { limit_id: "other".into(), window_minutes: None, used_percent: 101.0, resets_at: None },
                ],
            }
        );
    }
}
