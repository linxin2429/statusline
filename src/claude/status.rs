// Claude Code 写入 stdin 的状态 JSON（原版 StatusJSONSchema）。
// 两层 Option 表示 nullable().optional()：外层 None 为缺省，Some(None) 为 null。
// 声明的数字字段接受数字或数字字符串；类型不符时整份输入无效（stderr 报错，退出码 1）。

use super::json_check::{self, Check, Obj, Path, expected, fail};
use serde_json::{Number, Value};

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
    /// 规范化后的声明字段，按校验顺序（即原版 schema 顺序）：未知子键已去掉、数字字符串已转为数字。
    /// custom-command 把它与 `extra` 序列化后写到命令的 stdin
    pub normalized: Fields,
    /// 未声明的顶层键，按输入顺序原样保留
    pub extra: Vec<(String, Value)>,
}

/// 规范化后的字段值：声明的子对象保留校验顺序，其余为普通 JSON 值
#[derive(Clone, Debug, PartialEq)]
pub enum Normalized {
    Value(Value),
    Object(Fields),
}

/// 声明的字段，按校验顺序
pub type Fields = Vec<(&'static str, Normalized)>;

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

/// 一个字段的校验结果：类型化值与规范化后的值
type Parsed<T> = Check<(T, Normalized)>;

/// 数字的 JSON 值：整数写成整数（与 JS 的 JSON.stringify 相同）
pub fn number_value(n: f64) -> Value {
    if n.fract() == 0.0 && n.abs() < 9.007_199_254_740_992e15 {
        Value::Number(Number::from(n as i64))
    } else {
        Number::from_f64(n).map_or(Value::Null, Value::Number)
    }
}

fn string(v: &Value, path: &Path) -> Parsed<String> {
    Ok((json_check::string(v, path)?.to_string(), Normalized::Value(v.clone())))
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
fn coerced_number(v: &Value, path: &Path) -> Parsed<f64> {
    let n = match v {
        Value::String(s) => string_to_number(s).filter(|n| n.is_finite()).ok_or_else(|| expected(path, "number, received string"))?,
        _ => json_check::finite_number(v, path)?,
    };
    Ok((n, Normalized::Value(number_value(n))))
}

fn nullable<T>(v: &Value, path: &Path, f: impl FnOnce(&Value, &Path) -> Parsed<T>) -> Parsed<Option<T>> {
    if v.is_null() { Ok((None, Normalized::Value(Value::Null))) } else { f(v, path).map(|(value, n)| (Some(value), n)) }
}

/// 校验声明的键并按调用顺序记录规范化结果，未知键丢弃
struct ObjectBuilder<'a> {
    obj: Obj<'a>,
    out: Fields,
}

impl<'a> ObjectBuilder<'a> {
    fn new(v: &'a Value, path: Path<'a>) -> Check<Self> {
        Ok(ObjectBuilder { obj: Obj::new(v, path)?, out: Vec::new() })
    }

    fn opt<T>(&mut self, key: &'static str, f: impl FnOnce(&Value, &Path) -> Parsed<T>) -> Check<Option<T>> {
        let Some((value, n)) = self.obj.opt(key, f)? else {
            return Ok(None);
        };
        self.out.push((key, n));
        Ok(Some(value))
    }

    fn finish<T>(self, value: T) -> (T, Normalized) {
        (value, Normalized::Object(self.out))
    }

    /// 顶层对象：声明字段的规范化结果，以及没有校验过的键（按输入顺序原样复制）
    fn finish_with_extras(self) -> (Fields, Vec<(String, Value)>) {
        let extra =
            self.obj.map.iter().filter(|(k, _)| !self.out.iter().any(|(d, _)| d == k)).map(|(k, v)| (k.clone(), v.clone())).collect();
        (self.out, extra)
    }
}

fn model(v: &Value, path: &Path) -> Parsed<ModelField> {
    if let Value::String(s) = v {
        return Ok((ModelField::Name(s.clone()), Normalized::Value(v.clone())));
    }
    let mut b = ObjectBuilder::new(v, *path).map_err(|_| fail(path, "invalid union"))?;
    let id = b.opt("id", string)?;
    let display_name = b.opt("display_name", string)?;
    Ok(b.finish(ModelField::Info { id, display_name }))
}

fn workspace(v: &Value, path: &Path) -> Parsed<Workspace> {
    let mut b = ObjectBuilder::new(v, *path)?;
    let w = Workspace { current_dir: b.opt("current_dir", string)?, project_dir: b.opt("project_dir", string)? };
    Ok(b.finish(w))
}

fn output_style(v: &Value, path: &Path) -> Parsed<OutputStyle> {
    let mut b = ObjectBuilder::new(v, *path)?;
    let o = OutputStyle { name: b.opt("name", string)? };
    Ok(b.finish(o))
}

fn effort(v: &Value, path: &Path) -> Parsed<Effort> {
    let mut b = ObjectBuilder::new(v, *path)?;
    let e = Effort { level: b.opt("level", |v, p| nullable(v, p, string))? };
    Ok(b.finish(e))
}

fn cost(v: &Value, path: &Path) -> Parsed<Cost> {
    let mut b = ObjectBuilder::new(v, *path)?;
    let c = Cost {
        total_cost_usd: b.opt("total_cost_usd", coerced_number)?,
        total_duration_ms: b.opt("total_duration_ms", coerced_number)?,
        total_api_duration_ms: b.opt("total_api_duration_ms", coerced_number)?,
        total_lines_added: b.opt("total_lines_added", coerced_number)?,
        total_lines_removed: b.opt("total_lines_removed", coerced_number)?,
    };
    Ok(b.finish(c))
}

fn current_usage(v: &Value, path: &Path) -> Parsed<CurrentUsage> {
    if let Ok((n, normalized)) = coerced_number(v, path) {
        return Ok((CurrentUsage::Number(n), normalized));
    }
    let mut b = ObjectBuilder::new(v, *path).map_err(|_| fail(path, "invalid union"))?;
    let u = Usage {
        input_tokens: b.opt("input_tokens", coerced_number)?,
        output_tokens: b.opt("output_tokens", coerced_number)?,
        cache_creation_input_tokens: b.opt("cache_creation_input_tokens", coerced_number)?,
        cache_read_input_tokens: b.opt("cache_read_input_tokens", coerced_number)?,
    };
    Ok(b.finish(CurrentUsage::Usage(u)))
}

fn nullable_number(v: &Value, p: &Path) -> Parsed<Option<f64>> {
    nullable(v, p, coerced_number)
}

fn context_window(v: &Value, path: &Path) -> Parsed<ContextWindow> {
    let mut b = ObjectBuilder::new(v, *path)?;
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

fn vim(v: &Value, path: &Path) -> Parsed<Vim> {
    let mut b = ObjectBuilder::new(v, *path)?;
    let m = Vim { mode: b.opt("mode", string)? };
    Ok(b.finish(m))
}

fn worktree(v: &Value, path: &Path) -> Parsed<Worktree> {
    let mut b = ObjectBuilder::new(v, *path)?;
    let w = Worktree {
        name: b.opt("name", string)?,
        path: b.opt("path", string)?,
        branch: b.opt("branch", string)?,
        original_cwd: b.opt("original_cwd", string)?,
        original_branch: b.opt("original_branch", string)?,
    };
    Ok(b.finish(w))
}

fn period(v: &Value, path: &Path) -> Parsed<RateLimitPeriod> {
    let mut b = ObjectBuilder::new(v, *path)?;
    let p =
        RateLimitPeriod { used_percentage: b.opt("used_percentage", nullable_number)?, resets_at: b.opt("resets_at", nullable_number)? };
    Ok(b.finish(p))
}

fn rate_limits(v: &Value, path: &Path) -> Parsed<RateLimits> {
    let mut b = ObjectBuilder::new(v, *path)?;
    let r = RateLimits {
        five_hour: b.opt("five_hour", period)?,
        seven_day: b.opt("seven_day", period)?,
        seven_day_sonnet: b.opt("seven_day_sonnet", |v, p| nullable(v, p, period))?,
        seven_day_opus: b.opt("seven_day_opus", |v, p| nullable(v, p, period))?,
    };
    Ok(b.finish(r))
}

/// 校验 stdin JSON
pub fn parse_status(v: &Value) -> Check<StatusJson> {
    let mut b = ObjectBuilder::new(v, Path::NamedRoot("status"))?;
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
        ..StatusJson::default()
    };
    (data.normalized, data.extra) = b.finish_with_extras();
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
        let value = |v: Value| Normalized::Value(v);
        assert_eq!(
            d.normalized,
            vec![
                ("session_id", value("s".into())),
                ("cost", Normalized::Object(vec![("total_cost_usd", value(1.5.into()))])),
                ("context_window", Normalized::Object(vec![("current_usage", value(7.into())), ("used_percentage", value(Value::Null))])),
            ]
        );
        assert_eq!(d.extra, vec![("zzz".to_string(), serde_json::json!({"k": 1}))]);
        let cw = d.context_window.unwrap().unwrap();
        assert_eq!(cw.current_usage, Some(Some(CurrentUsage::Number(7.0))));
        assert_eq!(cw.used_percentage, Some(None));
    }

    #[test]
    fn rejects_invalid() {
        let err = |text| parse(text).unwrap_err();
        assert_eq!(err(r#"{"model":5}"#), "status.model: invalid union");
        assert_eq!(err(r#"{"cost":null}"#), "status.cost: expected object");
        assert_eq!(err(r#"{"cost":{"total_cost_usd":"abc"}}"#), "status.cost.total_cost_usd: expected number, received string");
        assert_eq!(
            err(r#"{"context_window":{"current_usage":{"input_tokens":true}}}"#),
            "status.context_window.current_usage.input_tokens: expected number"
        );
        assert_eq!(err(r#"{"rate_limits":{"five_hour":null}}"#), "status.rate_limits.five_hour: expected object");
        assert_eq!(err("[]"), "status: expected object");
        assert!(parse(r#"{"cost":{"total_cost_usd":"  "}}"#).is_err());
        // JS trim 去 U+FEFF、不去 U+0085
        assert_eq!(parse("{\"cost\":{\"total_cost_usd\":\"\u{FEFF}1.50\"}}").unwrap().cost.unwrap().total_cost_usd, Some(1.5));
        assert!(parse("{\"cost\":{\"total_cost_usd\":\"\u{85}1.50\"}}").is_err());
        assert!(parse(r#"{"rate_limits":{"seven_day_opus":null}}"#).is_ok());
        assert!(parse(r#"{"effort":{"level":null}}"#).is_ok());
        assert!(parse(r#"{"model":"opus"}"#).unwrap().model == Some(ModelField::Name("opus".into())));
        let c = parse(r#"{"cost":{"total_duration_ms":"0x10","total_cost_usd":".5","total_lines_added":"1e3"}}"#).unwrap().cost.unwrap();
        assert_eq!((c.total_duration_ms, c.total_cost_usd, c.total_lines_added), (Some(16.0), Some(0.5), Some(1000.0)));
    }
}
