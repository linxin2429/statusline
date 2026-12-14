// Claude Code 写入 stdin 的状态 JSON（原版 StatusJSONSchema）。
// 两层 Option 表示 nullable().optional()：外层 None 为缺省，Some(None) 为 null。
// 声明的数字字段接受数字或数字字符串；类型不符时整份输入无效（stderr 报错，退出码 1）。

use serde_json::{Map, Number, Value};

pub type Nullable<T> = Option<Option<T>>;

#[derive(Clone, Debug, PartialEq)]
pub enum ModelField {
    Name(String),
    Info { id: Option<String>, display_name: Option<String> },
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Workspace {
    pub current_dir: Option<String>,
    pub project_dir: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct OutputStyle {
    pub name: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Effort {
    pub level: Nullable<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Cost {
    pub total_cost_usd: Option<f64>,
    pub total_duration_ms: Option<f64>,
    pub total_api_duration_ms: Option<f64>,
    pub total_lines_added: Option<f64>,
    pub total_lines_removed: Option<f64>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Usage {
    pub input_tokens: Option<f64>,
    pub output_tokens: Option<f64>,
    pub cache_creation_input_tokens: Option<f64>,
    pub cache_read_input_tokens: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum CurrentUsage {
    Number(f64),
    Usage(Usage),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ContextWindow {
    pub context_window_size: Nullable<f64>,
    pub total_input_tokens: Nullable<f64>,
    pub total_output_tokens: Nullable<f64>,
    pub current_usage: Nullable<CurrentUsage>,
    pub used_percentage: Nullable<f64>,
    pub remaining_percentage: Nullable<f64>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Vim {
    pub mode: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Worktree {
    pub name: Option<String>,
    pub path: Option<String>,
    pub branch: Option<String>,
    pub original_cwd: Option<String>,
    pub original_branch: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RateLimitPeriod {
    pub used_percentage: Nullable<f64>,
    /// Unix 秒
    pub resets_at: Nullable<f64>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RateLimits {
    pub five_hour: Option<RateLimitPeriod>,
    pub seven_day: Option<RateLimitPeriod>,
    pub seven_day_sonnet: Nullable<RateLimitPeriod>,
    pub seven_day_opus: Nullable<RateLimitPeriod>,
}

/// 校验后的 stdin 数据
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StatusJson {
    pub hook_event_name: Option<String>,
    pub session_id: Option<String>,
    pub transcript_path: Option<String>,
    pub cwd: Option<String>,
    pub model: Option<ModelField>,
    pub workspace: Option<Workspace>,
    pub version: Option<String>,
    pub output_style: Option<OutputStyle>,
    pub effort: Nullable<Effort>,
    pub cost: Option<Cost>,
    pub context_window: Nullable<ContextWindow>,
    pub vim: Nullable<Vim>,
    pub worktree: Nullable<Worktree>,
    pub rate_limits: Nullable<RateLimits>,
    /// 规范化后的对象：声明的字段去掉未知子键、数字字符串已转为数字，未声明的顶层键原样保留。
    /// custom-command 把它序列化后写到命令的 stdin；其他 widget 需要未声明的字段时也从这里读。
    pub normalized: Map<String, Value>,
}

impl StatusJson {
    /// 非空的 `transcript_path`
    pub fn transcript_path(&self) -> Option<&str> {
        self.transcript_path.as_deref().filter(|p| !p.is_empty())
    }

    /// 非空的 `session_id`
    pub fn session_id(&self) -> Option<&str> {
        self.session_id.as_deref().filter(|s| !s.is_empty())
    }
}

type Check<T> = Result<T, String>;

/// 一个字段的校验结果：类型化值与规范化后的 JSON 值
struct Field<T> {
    value: T,
    json: Value,
}

fn field<T>(value: T, json: Value) -> Field<T> {
    Field { value, json }
}

/// 数字的 JSON 值：整数写成整数（与 JS 的 JSON.stringify 相同）
pub fn number_value(n: f64) -> Value {
    if n.fract() == 0.0 && n.abs() < 9.007_199_254_740_992e15 {
        Value::Number(Number::from(n as i64))
    } else {
        Number::from_f64(n).map_or(Value::Null, Value::Number)
    }
}

fn string(v: &Value, path: &str) -> Check<Field<String>> {
    match v {
        Value::String(s) => Ok(field(s.clone(), v.clone())),
        _ => Err(format!("{path}: expected string")),
    }
}

/// 字符串转数字（JS `Number(s)`）：十进制，或不带符号的 0x/0o/0b 整数
fn string_to_number(s: &str) -> Option<f64> {
    let t = super::fmt::js_trim(s);
    let radix = |p: &str, r: u32| t.get(..2).filter(|h| h.eq_ignore_ascii_case(p)).and_then(|_| u64::from_str_radix(&t[2..], r).ok());
    if let Some(n) = radix("0x", 16).or_else(|| radix("0o", 8)).or_else(|| radix("0b", 2)) {
        return Some(n as f64);
    }
    // Rust 还接受 inf/nan，随后被有限性检查拒绝，与 JS 结果相同
    t.parse::<f64>().ok()
}

/// 数字或可转为有限数的字符串
fn coerced_number(v: &Value, path: &str) -> Check<Field<f64>> {
    let n = match v {
        Value::Number(n) => n.as_f64().ok_or_else(|| format!("{path}: expected number"))?,
        Value::String(s) => string_to_number(s).ok_or_else(|| format!("{path}: expected number, received string"))?,
        _ => return Err(format!("{path}: expected number")),
    };
    if !n.is_finite() {
        return Err(format!("{path}: expected number"));
    }
    Ok(field(n, number_value(n)))
}

fn nullable<T>(v: &Value, path: &str, f: impl FnOnce(&Value, &str) -> Check<Field<T>>) -> Check<Field<Option<T>>> {
    if v.is_null() {
        Ok(field(None, Value::Null))
    } else {
        let Field { value, json } = f(v, path)?;
        Ok(field(Some(value), json))
    }
}

/// 校验声明的键并丢弃未知键
struct ObjectBuilder<'a> {
    input: &'a Map<String, Value>,
    path: &'a str,
    out: Map<String, Value>,
}

impl<'a> ObjectBuilder<'a> {
    fn new(v: &'a Value, path: &'a str) -> Check<Self> {
        match v.as_object() {
            Some(input) => Ok(ObjectBuilder { input, path, out: Map::new() }),
            None => Err(format!("{path}: expected object")),
        }
    }

    fn opt<T>(&mut self, key: &str, f: impl FnOnce(&Value, &str) -> Check<Field<T>>) -> Check<Option<T>> {
        let Some(v) = self.input.get(key) else {
            return Ok(None);
        };
        let Field { value, json } = f(v, &format!("{}.{key}", self.path))?;
        self.out.insert(key.to_string(), json);
        Ok(Some(value))
    }

    fn finish<T>(self, value: T) -> Field<T> {
        field(value, Value::Object(self.out))
    }
}

fn model(v: &Value, path: &str) -> Check<Field<ModelField>> {
    if let Value::String(s) = v {
        return Ok(field(ModelField::Name(s.clone()), v.clone()));
    }
    let mut b = ObjectBuilder::new(v, path).map_err(|_| format!("{path}: invalid union"))?;
    let id = b.opt("id", string)?;
    let display_name = b.opt("display_name", string)?;
    Ok(b.finish(ModelField::Info { id, display_name }))
}

fn workspace(v: &Value, path: &str) -> Check<Field<Workspace>> {
    let mut b = ObjectBuilder::new(v, path)?;
    let w = Workspace { current_dir: b.opt("current_dir", string)?, project_dir: b.opt("project_dir", string)? };
    Ok(b.finish(w))
}

fn output_style(v: &Value, path: &str) -> Check<Field<OutputStyle>> {
    let mut b = ObjectBuilder::new(v, path)?;
    let o = OutputStyle { name: b.opt("name", string)? };
    Ok(b.finish(o))
}

fn effort(v: &Value, path: &str) -> Check<Field<Effort>> {
    let mut b = ObjectBuilder::new(v, path)?;
    let e = Effort { level: b.opt("level", |v, p| nullable(v, p, string))? };
    Ok(b.finish(e))
}

fn cost(v: &Value, path: &str) -> Check<Field<Cost>> {
    let mut b = ObjectBuilder::new(v, path)?;
    let c = Cost {
        total_cost_usd: b.opt("total_cost_usd", coerced_number)?,
        total_duration_ms: b.opt("total_duration_ms", coerced_number)?,
        total_api_duration_ms: b.opt("total_api_duration_ms", coerced_number)?,
        total_lines_added: b.opt("total_lines_added", coerced_number)?,
        total_lines_removed: b.opt("total_lines_removed", coerced_number)?,
    };
    Ok(b.finish(c))
}

fn current_usage(v: &Value, path: &str) -> Check<Field<CurrentUsage>> {
    if let Ok(Field { value, json }) = coerced_number(v, path) {
        return Ok(field(CurrentUsage::Number(value), json));
    }
    let mut b = ObjectBuilder::new(v, path).map_err(|_| format!("{path}: invalid union"))?;
    let u = Usage {
        input_tokens: b.opt("input_tokens", coerced_number)?,
        output_tokens: b.opt("output_tokens", coerced_number)?,
        cache_creation_input_tokens: b.opt("cache_creation_input_tokens", coerced_number)?,
        cache_read_input_tokens: b.opt("cache_read_input_tokens", coerced_number)?,
    };
    Ok(b.finish(CurrentUsage::Usage(u)))
}

fn nullable_number(v: &Value, p: &str) -> Check<Field<Option<f64>>> {
    nullable(v, p, coerced_number)
}

fn context_window(v: &Value, path: &str) -> Check<Field<ContextWindow>> {
    let mut b = ObjectBuilder::new(v, path)?;
    let c = ContextWindow {
        context_window_size: b.opt("context_window_size", nullable_number)?,
        total_input_tokens: b.opt("total_input_tokens", nullable_number)?,
        total_output_tokens: b.opt("total_output_tokens", nullable_number)?,
        current_usage: b.opt("current_usage", |v, p| nullable(v, p, current_usage))?,
        used_percentage: b.opt("used_percentage", nullable_number)?,
        remaining_percentage: b.opt("remaining_percentage", nullable_number)?,
    };
    Ok(b.finish(c))
}

fn vim(v: &Value, path: &str) -> Check<Field<Vim>> {
    let mut b = ObjectBuilder::new(v, path)?;
    let m = Vim { mode: b.opt("mode", string)? };
    Ok(b.finish(m))
}

fn worktree(v: &Value, path: &str) -> Check<Field<Worktree>> {
    let mut b = ObjectBuilder::new(v, path)?;
    let w = Worktree {
        name: b.opt("name", string)?,
        path: b.opt("path", string)?,
        branch: b.opt("branch", string)?,
        original_cwd: b.opt("original_cwd", string)?,
        original_branch: b.opt("original_branch", string)?,
    };
    Ok(b.finish(w))
}

fn period(v: &Value, path: &str) -> Check<Field<RateLimitPeriod>> {
    let mut b = ObjectBuilder::new(v, path)?;
    let p =
        RateLimitPeriod { used_percentage: b.opt("used_percentage", nullable_number)?, resets_at: b.opt("resets_at", nullable_number)? };
    Ok(b.finish(p))
}

fn rate_limits(v: &Value, path: &str) -> Check<Field<RateLimits>> {
    let mut b = ObjectBuilder::new(v, path)?;
    let r = RateLimits {
        five_hour: b.opt("five_hour", period)?,
        seven_day: b.opt("seven_day", period)?,
        seven_day_sonnet: b.opt("seven_day_sonnet", |v, p| nullable(v, p, period))?,
        seven_day_opus: b.opt("seven_day_opus", |v, p| nullable(v, p, period))?,
    };
    Ok(b.finish(r))
}

const DECLARED: [&str; 14] = [
    "hook_event_name",
    "session_id",
    "transcript_path",
    "cwd",
    "model",
    "workspace",
    "version",
    "output_style",
    "effort",
    "cost",
    "context_window",
    "vim",
    "worktree",
    "rate_limits",
];

/// 校验 stdin JSON
pub fn parse_status(v: &Value) -> Check<StatusJson> {
    let mut b = ObjectBuilder::new(v, "status")?;
    let mut data = StatusJson {
        hook_event_name: b.opt("hook_event_name", string)?,
        session_id: b.opt("session_id", string)?,
        transcript_path: b.opt("transcript_path", string)?,
        cwd: b.opt("cwd", string)?,
        model: b.opt("model", model)?,
        workspace: b.opt("workspace", workspace)?,
        version: b.opt("version", string)?,
        output_style: b.opt("output_style", output_style)?,
        effort: b.opt("effort", |v, p| nullable(v, p, effort))?,
        cost: b.opt("cost", cost)?,
        context_window: b.opt("context_window", |v, p| nullable(v, p, context_window))?,
        vim: b.opt("vim", |v, p| nullable(v, p, vim))?,
        worktree: b.opt("worktree", |v, p| nullable(v, p, worktree))?,
        rate_limits: b.opt("rate_limits", |v, p| nullable(v, p, rate_limits))?,
        normalized: Map::new(),
    };
    for (k, v) in b.input {
        if !DECLARED.contains(&k.as_str()) {
            b.out.insert(k.clone(), v.clone());
        }
    }
    data.normalized = b.out;
    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Check<StatusJson> {
        parse_status(&serde_json::from_str(text).unwrap())
    }

    #[test]
    fn coerces_numbers_and_normalizes() {
        let d = parse(r#"{"zzz":{"k":1},"cost":{"total_cost_usd":" 1.50 ","x":1},"session_id":"s","context_window":{"current_usage":"7","used_percentage":null}}"#).unwrap();
        assert_eq!(d.cost.as_ref().unwrap().total_cost_usd, Some(1.5));
        assert_eq!(
            serde_json::to_string(&d.normalized).unwrap(),
            r#"{"context_window":{"current_usage":7,"used_percentage":null},"cost":{"total_cost_usd":1.5},"session_id":"s","zzz":{"k":1}}"#
        );
        let cw = d.context_window.unwrap().unwrap();
        assert_eq!(cw.current_usage, Some(Some(CurrentUsage::Number(7.0))));
        assert_eq!(cw.used_percentage, Some(None));
    }

    #[test]
    fn rejects_invalid() {
        assert!(parse(r#"{"model":5}"#).is_err());
        assert!(parse(r#"{"cost":null}"#).is_err());
        assert!(parse(r#"{"cost":{"total_cost_usd":"abc"}}"#).is_err());
        assert!(parse(r#"{"cost":{"total_cost_usd":"  "}}"#).is_err());
        // JS trim 去 U+FEFF、不去 U+0085
        assert_eq!(parse("{\"cost\":{\"total_cost_usd\":\"\u{FEFF}1.50\"}}").unwrap().cost.unwrap().total_cost_usd, Some(1.5));
        assert!(parse("{\"cost\":{\"total_cost_usd\":\"\u{85}1.50\"}}").is_err());
        assert!(parse(r#"{"rate_limits":{"five_hour":null}}"#).is_err());
        assert!(parse(r#"[]"#).is_err());
        assert!(parse(r#"{"rate_limits":{"seven_day_opus":null}}"#).is_ok());
        assert!(parse(r#"{"effort":{"level":null}}"#).is_ok());
        assert!(parse(r#"{"model":"opus"}"#).unwrap().model == Some(ModelField::Name("opus".into())));
        let c = parse(r#"{"cost":{"total_duration_ms":"0x10","total_cost_usd":".5","total_lines_added":"1e3"}}"#).unwrap().cost.unwrap();
        assert_eq!((c.total_duration_ms, c.total_cost_usd, c.total_lines_added), (Some(16.0), Some(0.5), Some(1000.0)));
    }
}
