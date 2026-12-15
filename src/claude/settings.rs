// ccstatusline 配置（settings.json，v3 格式）：校验、默认值与旧版本迁移。迁移只在内存中进行，从不写回文件。

use super::json_check::{Check, Obj, Path, array_of, boolean, fail, finite_number, object, string};
use super::widgets::{Widget, misc};
use serde_json::{Map, Value};
use std::fs;
use std::io;

pub const CURRENT_VERSION: f64 = 3.0;

/// item 的 `type`，加载时解析一次
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ItemKind {
    Separator,
    FlexSeparator,
    Widget(Widget),
    /// 未注册的类型：渲染为空，默认色为白
    #[default]
    Unknown,
}

impl ItemKind {
    fn parse(type_name: &str) -> Self {
        match type_name {
            "separator" => ItemKind::Separator,
            "flex-separator" => ItemKind::FlexSeparator,
            other => Widget::parse(other).map_or(ItemKind::Unknown, ItemKind::Widget),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Dim {
    Bool(bool),
    Parens,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Merge {
    Bool(bool),
    NoPadding,
}

impl Merge {
    /// `true` 或 `"no-padding"`
    pub fn is_truthy(self) -> bool {
        !matches!(self, Merge::Bool(false))
    }
}

/// 一个 widget 配置项（未知键已丢弃）
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Item {
    pub kind: ItemKind,
    pub color: Option<String>,
    pub background_color: Option<String>,
    pub bold: Option<bool>,
    pub dim: Option<Dim>,
    pub character: Option<String>,
    pub raw_value: Option<bool>,
    pub custom_text: Option<String>,
    pub custom_symbol: Option<String>,
    pub command_path: Option<String>,
    pub max_width: Option<f64>,
    pub preserve_colors: Option<bool>,
    pub timeout: Option<f64>,
    pub merge: Option<Merge>,
    pub exclude_from_auto_align: Option<bool>,
    pub metadata: Option<Vec<(String, String)>>,
}

impl Item {
    /// `metadata[key]`
    pub fn metadata(&self, key: &str) -> Option<&str> {
        self.metadata.as_ref()?.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }

    /// 布尔开关：`metadata[key] === "true"`
    pub fn metadata_flag(&self, key: &str) -> bool {
        self.metadata(key) == Some("true")
    }

    /// 只输出值、不带标签（minimalistMode 时加载配置已把每个 item 的 rawValue 置为 true）
    pub fn raw_value(&self) -> bool {
        self.raw_value == Some(true)
    }

    pub fn bold(&self) -> bool {
        self.bold == Some(true)
    }

    pub fn preserve_colors(&self) -> bool {
        self.preserve_colors == Some(true)
    }

    /// 与下一个 widget 合并
    pub fn merges(&self) -> bool {
        self.merge.is_some_and(Merge::is_truthy)
    }

    pub fn exclude_from_auto_align(&self) -> bool {
        self.exclude_from_auto_align == Some(true)
    }

    pub fn is_separator(&self) -> bool {
        self.kind == ItemKind::Separator
    }

    pub fn is_flex_separator(&self) -> bool {
        self.kind == ItemKind::FlexSeparator
    }

    /// 分隔符或 flex 分隔符：只影响布局，不渲染内容
    pub fn is_layout(&self) -> bool {
        matches!(self.kind, ItemKind::Separator | ItemKind::FlexSeparator)
    }

    /// 已注册的 widget；布局项与未注册的类型为 None
    pub fn widget(&self) -> Option<Widget> {
        match self.kind {
            ItemKind::Widget(w) => Some(w),
            _ => None,
        }
    }

    /// 未配置 color 时的颜色：已注册的 widget 用其默认色，否则为 `"white"`
    pub fn default_color(&self) -> &'static str {
        self.widget().map_or("white", Widget::default_color)
    }

    /// 开启 preserveColors 的 custom-command：保留命令输出自带的颜色
    pub fn keeps_command_colors(&self) -> bool {
        self.kind == ItemKind::Widget(Widget::Misc(misc::Kind::CustomCommand)) && self.preserve_colors()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlexMode {
    Full,
    FullMinus40,
    FullUntilCompact,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaddingSide {
    Both,
    Left,
    Right,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PowerlineConfig {
    pub enabled: bool,
    pub separators: Vec<String>,
    pub separator_invert_background: Vec<bool>,
    pub start_caps: Vec<String>,
    pub end_caps: Vec<String>,
    pub theme: Option<String>,
    pub auto_align: bool,
    pub continue_theme_across_lines: bool,
}

impl Default for PowerlineConfig {
    fn default() -> Self {
        PowerlineConfig {
            enabled: false,
            separators: vec!["\u{E0B0}".to_string()],
            separator_invert_background: vec![false],
            start_caps: Vec::new(),
            end_caps: Vec::new(),
            theme: None,
            auto_align: false,
            continue_theme_across_lines: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub lines: Vec<Vec<Item>>,
    pub flex_mode: FlexMode,
    pub compact_threshold: f64,
    pub color_level: u8,
    pub default_separator: Option<String>,
    pub default_padding: Option<String>,
    pub default_padding_side: PaddingSide,
    pub inherit_separator_colors: bool,
    pub override_background_color: Option<String>,
    pub override_foreground_color: Option<String>,
    pub global_bold: bool,
    pub git_cache_ttl_seconds: f64,
    pub minimalist_mode: bool,
    pub powerline: PowerlineConfig,
    /// `codex.lines`：Codex 状态栏的行，见 [`Settings::into_codex`]
    pub codex_lines: Option<Vec<Vec<Item>>>,
}

fn item(type_name: &str, color: Option<&str>) -> Item {
    Item { kind: ItemKind::parse(type_name), color: color.map(Into::into), ..Item::default() }
}

/// minimalistMode：所有 widget 只输出值
fn force_raw_values(lines: &mut [Vec<Item>]) {
    lines.iter_mut().flatten().for_each(|item| item.raw_value = Some(true));
}

/// 内置的 Codex 默认行：模型与推理级别、项目名、剩余上下文、已用 token、运行状态、输出速率、分支、PR，颜色接近原 Codex 状态栏
fn codex_default_lines() -> Vec<Vec<Item>> {
    let separator = |character: &str| Item { kind: ItemKind::Separator, character: Some(character.into()), ..Item::default() };
    let widget = |type_name: &str, color: &str, raw: bool, metadata: &[&str]| Item {
        raw_value: raw.then_some(true),
        metadata: (!metadata.is_empty()).then(|| metadata.iter().map(|key| (key.to_string(), "true".to_string())).collect()),
        ..item(type_name, Some(color))
    };
    let dot = || separator(" · ");
    vec![vec![
        widget("model", "cyan", true, &[]),
        separator(" "),
        widget("thinking-effort", "cyan", true, &[]),
        dot(),
        widget("git-root-dir", "blue", false, &["hideNoGit"]),
        dot(),
        widget("context-percentage", "green", false, &["inverse"]),
        dot(),
        widget("tokens-total", "yellow", false, &[]),
        dot(),
        widget("run-state", "brightCyan", true, &[]),
        dot(),
        widget("output-speed", "brightCyan", true, &[]),
        dot(),
        widget("git-branch", "magenta", false, &["hideNoGit"]),
        dot(),
        widget("git-review", "green", false, &["hideNoGit", "hideStatus", "hideTitle"]),
    ]]
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            lines: vec![
                vec![
                    item("model", Some("cyan")),
                    item("separator", None),
                    item("context-length", Some("brightBlack")),
                    item("separator", None),
                    item("git-branch", Some("magenta")),
                    item("separator", None),
                    item("git-changes", Some("yellow")),
                ],
                Vec::new(),
                Vec::new(),
            ],
            flex_mode: FlexMode::FullMinus40,
            compact_threshold: 60.0,
            color_level: 2,
            default_separator: None,
            default_padding: None,
            default_padding_side: PaddingSide::Both,
            inherit_separator_colors: false,
            override_background_color: None,
            override_foreground_color: None,
            global_bold: false,
            git_cache_ttl_seconds: 5.0,
            minimalist_mode: false,
            powerline: PowerlineConfig::default(),
            codex_lines: None,
        }
    }
}

impl Settings {
    /// 按行、按 item 顺序遍历所有 item
    pub fn items(&self) -> impl Iterator<Item = &Item> {
        self.lines.iter().flatten()
    }

    /// 是否配置了指定的 widget
    pub fn has(&self, widget: Widget) -> bool {
        self.items().any(|i| i.widget() == Some(widget))
    }

    /// Codex 模式使用的配置：`lines` 换成 `codex.lines`，没有时换成内置的 Codex 默认行；其他设置不变
    pub fn into_codex(mut self) -> Settings {
        self.lines = match self.codex_lines.take() {
            Some(lines) => lines,
            None => {
                let mut lines = codex_default_lines();
                if self.minimalist_mode {
                    force_raw_values(&mut lines);
                }
                lines
            }
        };
        self
    }
}

// ---------- 校验 ----------

fn owned_string(v: &Value, p: &Path) -> Check<String> {
    string(v, p).map(str::to_string)
}

fn some_string(v: &Value, p: &Path) -> Check<Option<String>> {
    owned_string(v, p).map(Some)
}

/// 键存在时校验并写入 `slot`，缺省时保留 `slot` 中的默认值
fn set<'a, T>(o: &Obj<'a>, key: &str, f: impl FnOnce(&'a Value, &Path) -> Check<T>, slot: &mut T) -> Check<()> {
    if let Some(value) = o.opt(key, f)? {
        *slot = value;
    }
    Ok(())
}

/// 取值只能是 `true`/`false` 或一个特定字符串的选项（dim、merge）
fn bool_or<T>(v: &Value, p: &Path, from_bool: fn(bool) -> T, literal: &str, value: T) -> Check<T> {
    match v {
        Value::Bool(b) => Ok(from_bool(*b)),
        Value::String(s) if s == literal => Ok(value),
        _ => Err(fail(p, "invalid")),
    }
}

fn parse_item(v: &Value, p: &Path) -> Check<Item> {
    let o = Obj::new(v, *p)?;
    // id 是 schema 的必填字符串，渲染不使用
    o.req("id", string)?;
    let kind = ItemKind::parse(o.req("type", string)?);
    let dim = o.opt("dim", |v, p| bool_or(v, p, Dim::Bool, "parens", Dim::Parens))?;
    let merge = o.opt("merge", |v, p| bool_or(v, p, Merge::Bool, "no-padding", Merge::NoPadding))?;
    let metadata = o.opt("metadata", |v, p| {
        object(v, p)?.iter().map(|(k, x)| Ok((k.clone(), owned_string(x, &Path::Key(p, k))?))).collect::<Check<Vec<_>>>()
    })?;
    // hide 只存在于 schema，渲染不使用，但类型错误同样让配置无效
    o.opt("hide", boolean)?;
    Ok(Item {
        kind,
        color: o.opt("color", owned_string)?,
        background_color: o.opt("backgroundColor", owned_string)?,
        bold: o.opt("bold", boolean)?,
        dim,
        character: o.opt("character", owned_string)?,
        raw_value: o.opt("rawValue", boolean)?,
        custom_text: o.opt("customText", owned_string)?,
        custom_symbol: o.opt("customSymbol", owned_string)?,
        command_path: o.opt("commandPath", owned_string)?,
        max_width: o.opt("maxWidth", finite_number)?,
        preserve_colors: o.opt("preserveColors", boolean)?,
        timeout: o.opt("timeout", finite_number)?,
        merge,
        exclude_from_auto_align: o.opt("excludeFromAutoAlign", boolean)?,
        metadata,
    })
}

fn parse_lines(v: &Value, p: &Path) -> Check<Vec<Vec<Item>>> {
    array_of(v, p, |line, p| array_of(line, p, parse_item))
}

/// v3 的 `lines`：至少一行
fn non_empty_lines(v: &Value, p: &Path) -> Check<Vec<Vec<Item>>> {
    let lines = parse_lines(v, p)?;
    if lines.is_empty() { Err(fail(p, "too small")) } else { Ok(lines) }
}

/// `codex` 对象：目前只有 `lines`，规则与顶层 `lines` 相同
fn parse_codex(v: &Value, p: &Path) -> Check<Option<Vec<Vec<Item>>>> {
    Obj::new(v, *p)?.opt("lines", non_empty_lines)
}

fn parse_flex_mode(v: &Value, p: &Path) -> Check<FlexMode> {
    match v.as_str() {
        Some("full") => Ok(FlexMode::Full),
        Some("full-minus-40") => Ok(FlexMode::FullMinus40),
        Some("full-until-compact") => Ok(FlexMode::FullUntilCompact),
        _ => Err(fail(p, "invalid enum")),
    }
}

fn parse_padding_side(v: &Value, p: &Path) -> Check<PaddingSide> {
    match v.as_str() {
        Some("both") => Ok(PaddingSide::Both),
        Some("left") => Ok(PaddingSide::Left),
        Some("right") => Ok(PaddingSide::Right),
        _ => Err(fail(p, "invalid enum")),
    }
}

fn parse_color_level(v: &Value, p: &Path) -> Check<u8> {
    match v.as_f64() {
        Some(n) if n == 0.0 || n == 1.0 || n == 2.0 || n == 3.0 => Ok(n as u8),
        _ => Err(fail(p, "invalid literal")),
    }
}

fn ranged(v: &Value, p: &Path, min: f64, max: f64) -> Check<f64> {
    let n = finite_number(v, p)?;
    if n < min || n > max { Err(fail(p, "out of range")) } else { Ok(n) }
}

fn string_array(v: &Value, p: &Path) -> Check<Vec<String>> {
    array_of(v, p, owned_string)
}

fn parse_powerline(v: &Value, p: &Path) -> Check<PowerlineConfig> {
    let o = Obj::new(v, *p)?;
    let mut c = PowerlineConfig::default();
    set(&o, "enabled", boolean, &mut c.enabled)?;
    set(&o, "separators", string_array, &mut c.separators)?;
    set(&o, "separatorInvertBackground", |v, p| array_of(v, p, boolean), &mut c.separator_invert_background)?;
    set(&o, "startCaps", string_array, &mut c.start_caps)?;
    set(&o, "endCaps", string_array, &mut c.end_caps)?;
    set(&o, "theme", some_string, &mut c.theme)?;
    set(&o, "autoAlign", boolean, &mut c.auto_align)?;
    set(&o, "continueThemeAcrossLines", boolean, &mut c.continue_theme_across_lines)?;
    Ok(c)
}

fn valid_if(ok: bool, p: &Path) -> Check<()> {
    if ok { Ok(()) } else { Err(fail(p, "invalid")) }
}

/// `updatemessage` 与 `installation` 只被原版的 TUI/安装器使用，这里只校验形状（不合法时整份配置无效）
fn check_unused_fields(o: &Obj) -> Check<()> {
    o.opt("updatemessage", |v, p| {
        let u = Obj::new(v, *p)?;
        u.opt("message", |x, p| valid_if(x.is_null() || x.is_string(), p))?;
        u.opt("remaining", |x, p| valid_if(x.is_null() || x.as_f64().is_some_and(f64::is_finite), p))?;
        Ok(())
    })?;
    o.opt("installation", |v, p| {
        let inst = Obj::new(v, *p)?;
        // 各安装方式的 schema 不同：pinned 不含 packageManager，所以只在需要时校验它
        let package_manager = || inst.opt("packageManager", |x, p| x.as_str().ok_or_else(|| fail(p, "invalid")));
        let package_manager_in = |allowed: &[Option<&str>]| {
            let pm = package_manager()?;
            valid_if(allowed.contains(&pm), &Path::Key(p, "packageManager"))
        };
        match inst.map.get("method").and_then(Value::as_str) {
            Some("auto-update") => package_manager_in(&[Some("npm"), Some("bun")]),
            Some("pinned") => inst.opt("installedVersion", string).map(drop),
            Some("self-managed" | "unknown") => package_manager_in(&[None, Some("npm"), Some("bun"), Some("unknown")]),
            _ => Err(fail(&Path::Key(p, "method"), "invalid")),
        }
    })?;
    Ok(())
}

/// v3 schema 校验，缺省的键取 `Settings::default()` 中的值
pub fn parse_settings(v: &Value) -> Check<Settings> {
    let o = Obj::new(v, Path::Root("settings"))?;
    let mut s = Settings::default();
    set(&o, "lines", non_empty_lines, &mut s.lines)?;
    s.codex_lines = o.opt("codex", parse_codex)?.flatten();
    o.opt("version", finite_number)?;
    check_unused_fields(&o)?;
    set(&o, "flexMode", parse_flex_mode, &mut s.flex_mode)?;
    set(&o, "compactThreshold", |v, p| ranged(v, p, 1.0, 99.0), &mut s.compact_threshold)?;
    set(&o, "colorLevel", parse_color_level, &mut s.color_level)?;
    set(&o, "defaultSeparator", some_string, &mut s.default_separator)?;
    set(&o, "defaultPadding", some_string, &mut s.default_padding)?;
    set(&o, "defaultPaddingSide", parse_padding_side, &mut s.default_padding_side)?;
    set(&o, "inheritSeparatorColors", boolean, &mut s.inherit_separator_colors)?;
    set(&o, "overrideBackgroundColor", some_string, &mut s.override_background_color)?;
    set(&o, "overrideForegroundColor", some_string, &mut s.override_foreground_color)?;
    set(&o, "globalBold", boolean, &mut s.global_bold)?;
    set(&o, "gitCacheTtlSeconds", |v, p| ranged(v, p, 0.0, 60.0), &mut s.git_cache_ttl_seconds)?;
    set(&o, "minimalistMode", boolean, &mut s.minimalist_mode)?;
    set(&o, "powerline", parse_powerline, &mut s.powerline)?;
    if s.minimalist_mode {
        force_raw_values(&mut s.lines);
        if let Some(lines) = &mut s.codex_lines {
            force_raw_values(lines);
        }
    }
    Ok(s)
}

/// v1 格式中 `lines` 以外字段的类型
#[derive(Clone, Copy)]
enum V1Type {
    FlexMode,
    Number,
    ColorLevel,
    Str,
    Bool,
}

/// v1 的标量字段：校验 v1 配置与 v1 → v2 迁移共用
const V1_FIELDS: [(&str, V1Type); 9] = [
    ("flexMode", V1Type::FlexMode),
    ("compactThreshold", V1Type::Number),
    ("colorLevel", V1Type::ColorLevel),
    ("defaultSeparator", V1Type::Str),
    ("defaultPadding", V1Type::Str),
    ("inheritSeparatorColors", V1Type::Bool),
    ("overrideBackgroundColor", V1Type::Str),
    ("overrideForegroundColor", V1Type::Str),
    ("globalBold", V1Type::Bool),
];

impl V1Type {
    /// v1 schema 校验
    fn check(self, v: &Value, p: &Path) -> Check<()> {
        match self {
            V1Type::FlexMode => parse_flex_mode(v, p).map(drop),
            V1Type::Number => finite_number(v, p).map(drop),
            V1Type::ColorLevel => parse_color_level(v, p).map(drop),
            V1Type::Str => string(v, p).map(drop),
            V1Type::Bool => boolean(v, p).map(drop),
        }
    }

    /// 迁移时是否复制：只看 JSON 类型
    fn copies(self, v: &Value) -> bool {
        match self {
            V1Type::FlexMode | V1Type::Str => v.is_string(),
            V1Type::Number | V1Type::ColorLevel => v.is_number(),
            V1Type::Bool => v.is_boolean(),
        }
    }
}

/// 没有 `version` 键的配置是否符合 v1 格式
fn is_valid_v1(map: &Map<String, Value>) -> bool {
    let o = Obj { map, path: Path::Root("settings") };
    o.opt("lines", parse_lines).is_ok() && V1_FIELDS.iter().all(|&(key, t)| o.opt(key, |v, p| t.check(v, p)).is_ok())
}

// ---------- 迁移（作用于原始对象） ----------

/// `version` 是数字时取它，否则视为 1
fn detect_version(o: &Map<String, Value>) -> f64 {
    o.get("version").and_then(Value::as_f64).unwrap_or(1.0)
}

/// v1 → v2：只保留数组行中带字符串 type 的对象 item（defaultSeparator 非空时去掉 separator）与类型正确的 v1 字段
fn migrate_v1_to_v2(data: &Map<String, Value>) -> Map<String, Value> {
    let mut migrated = Map::new();
    if let Some(Value::Array(lines)) = data.get("lines") {
        let strip_separators = data.get("defaultSeparator").and_then(Value::as_str).is_some_and(|s| !s.is_empty());
        let processed = lines
            .iter()
            .filter_map(Value::as_array)
            .enumerate()
            .map(|(line_index, line)| {
                let items = line
                    .iter()
                    .filter_map(Value::as_object)
                    .filter(|item| item.get("type").is_some_and(Value::is_string))
                    .filter(|item| !(strip_separators && item.get("type").and_then(Value::as_str) == Some("separator")))
                    .enumerate()
                    .map(|(i, item)| {
                        let mut copy = item.clone();
                        // 原版生成随机 UUID，id 不参与渲染
                        copy.insert("id".into(), Value::String(format!("v1-{line_index}-{i}")));
                        Value::Object(copy)
                    })
                    .collect();
                Value::Array(items)
            })
            .collect();
        migrated.insert("lines".into(), Value::Array(processed));
    }
    for (key, t) in V1_FIELDS {
        if let Some(v) = data.get(key).filter(|v| t.copies(v)) {
            migrated.insert(key.into(), v.clone());
        }
    }
    migrated.insert("version".into(), Value::from(2));
    migrated
}

/// 逐级迁移到 v3；找不到对应迁移（如 version 为 0 或 2.5）时原样返回
fn migrate_config(mut data: Map<String, Value>) -> Map<String, Value> {
    let mut version = detect_version(&data);
    while version < CURRENT_VERSION {
        if version == 1.0 {
            data = migrate_v1_to_v2(&data);
            version = 2.0;
        } else if version == 2.0 {
            data.insert("version".into(), Value::from(3));
            version = 3.0;
        } else {
            break;
        }
    }
    data
}

// ---------- 加载 ----------

/// 加载失败的原因：此时使用默认配置并在状态栏前显示 `⚠ invalid config` 徽标
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoadError {
    InvalidJson,
    InvalidFormat,
    Unreadable,
}

pub struct Loaded {
    pub settings: Settings,
    pub error: Option<LoadError>,
}

/// 读取配置文件。文件不存在时使用默认配置（不写文件、不算错误）
pub fn load_settings(path: &std::path::Path) -> Loaded {
    let fail = |error: LoadError, msg: String| {
        eprintln!("statusline: {}: {msg}，使用默认配置", path.display());
        Loaded { settings: Settings::default(), error: Some(error) }
    };
    let bytes = match fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Loaded { settings: Settings::default(), error: None },
        Err(e) => return fail(LoadError::Unreadable, e.to_string()),
    };
    let raw: Value = match serde_json::from_str(&String::from_utf8_lossy(&bytes)) {
        Ok(v) => v,
        Err(e) => return fail(LoadError::InvalidJson, e.to_string()),
    };
    drop(bytes);
    load_value(raw).unwrap_or_else(|e| fail(LoadError::InvalidFormat, e))
}

/// 已解析的配置 JSON：按需迁移后做 v3 校验
fn load_value(raw: Value) -> Check<Loaded> {
    let data = match raw {
        Value::Object(o) if !o.contains_key("version") => {
            if !is_valid_v1(&o) {
                return Err("v1 配置格式无效".into());
            }
            Value::Object(migrate_config(o))
        }
        Value::Object(o) if detect_version(&o) < CURRENT_VERSION => Value::Object(migrate_config(o)),
        other => other,
    };
    Ok(Loaded { settings: parse_settings(&data)?, error: None })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::claude::widgets::{context, git};

    fn parse(t: &str) -> Check<Settings> {
        parse_settings(&serde_json::from_str(t).unwrap())
    }

    fn load(t: &str) -> Check<Settings> {
        load_value(serde_json::from_str(t).unwrap()).map(|l| l.settings)
    }

    #[test]
    fn schema_defaults_and_rejections() {
        assert_eq!(parse("{}").unwrap(), Settings::default());
        assert!(parse(r#"{"lines":[]}"#).is_err());
        assert_eq!(parse(r#"{"lines":[[]]}"#).unwrap().lines, vec![Vec::<Item>::new()]);
        assert!(parse(r#"{"colorLevel":4}"#).is_err());
        assert!(parse(r#"{"compactThreshold":0.5}"#).is_err());
        assert_eq!(parse(r#"{"compactThreshold":1.5}"#).unwrap().compact_threshold, 1.5);
        assert!(parse(r#"{"gitCacheTtlSeconds":61}"#).is_err());
        assert!(parse(r#"{"lines":[[{"id":"1","type":"x","metadata":{"a":1}}]]}"#).is_err());
        assert!(parse(r#"{"lines":[[{"id":"1"}]]}"#).is_err());
        assert!(parse(r#"{"installation":{"method":"x"}}"#).is_err());
        assert!(parse(r#"{"installation":{"method":"auto-update","packageManager":"npm"}}"#).is_ok());
        assert!(parse(r#"{"powerline":null}"#).is_err());
        assert!(parse(r#"{"updatemessage":{"message":null,"remaining":null}}"#).is_ok());
        assert!(parse(r#"{"updatemessage":{"remaining":"x"}}"#).is_err());
        assert!(parse(r#"{"unknown":1}"#).is_ok());
    }

    #[test]
    fn errors_carry_full_paths() {
        let err = |t| parse(t).unwrap_err();
        assert_eq!(err("[]"), "settings: expected object");
        assert_eq!(
            err(r#"{"lines":[[],[{"id":"a","type":"x"},{"id":"b","type":"x"},{"id":"c","type":"x","color":1}]]}"#),
            "lines[1][2].color: expected string"
        );
        assert_eq!(err(r#"{"lines":[[{"id":"a"}]]}"#), "lines[0][0].type: required");
        assert_eq!(err(r#"{"lines":[[],5]}"#), "lines[1]: expected array");
        assert_eq!(err(r#"{"lines":[]}"#), "lines: too small");
        assert_eq!(err(r#"{"lines":[[{"id":"a","type":"x","metadata":{"k":1}}]]}"#), "lines[0][0].metadata.k: expected string");
        assert_eq!(err(r#"{"lines":[[{"id":"a","type":"x","dim":"x"}]]}"#), "lines[0][0].dim: invalid");
        assert_eq!(
            err(r#"{"powerline":{"separatorInvertBackground":[true,1]}}"#),
            "powerline.separatorInvertBackground[1]: expected boolean"
        );
        assert_eq!(err(r#"{"colorLevel":4}"#), "colorLevel: invalid literal");
        assert_eq!(err(r#"{"gitCacheTtlSeconds":61}"#), "gitCacheTtlSeconds: out of range");
        assert_eq!(err(r#"{"installation":{"method":"auto-update"}}"#), "installation.packageManager: invalid");
        assert_eq!(err(r#"{"updatemessage":{"remaining":"x"}}"#), "updatemessage.remaining: invalid");
        // pinned 的 schema 不含 packageManager，类型不对也不影响
        assert!(parse(r#"{"installation":{"method":"pinned","packageManager":1}}"#).is_ok());
    }

    #[test]
    fn item_options() {
        let s = parse(
            r#"{"lines":[[{"id":"1","type":"git-pr","color":"hex:112233","backgroundColor":"bgRed","bold":true,"dim":"parens",
            "character":"|","rawValue":true,"maxWidth":10,"merge":"no-padding","excludeFromAutoAlign":true,"metadata":{"k":"v"}}]],
            "powerline":{"enabled":true,"theme":"nord"},"flexMode":"full","defaultPaddingSide":"left"}"#,
        )
        .unwrap();
        let it = &s.lines[0][0];
        assert_eq!(it.widget(), Some(Widget::Git(git::Kind::Review)));
        assert_eq!(it.dim, Some(Dim::Parens));
        assert_eq!(it.merge, Some(Merge::NoPadding));
        assert!(it.merges() && it.raw_value() && it.bold() && it.exclude_from_auto_align());
        assert_eq!(it.metadata("k"), Some("v"));
        assert_eq!(it.max_width, Some(10.0));
        assert!(s.powerline.enabled);
        assert_eq!(s.powerline.separators, vec!["\u{E0B0}".to_string()]);
        assert_eq!(s.powerline.theme.as_deref(), Some("nord"));
        assert_eq!(s.flex_mode, FlexMode::Full);
        assert_eq!(s.default_padding_side, PaddingSide::Left);
    }

    #[test]
    fn item_kinds_and_minimalist() {
        let s = parse(
            r#"{"minimalistMode":true,"lines":[[{"id":"1","type":"separator"},{"id":"2","type":"flex-separator"},
            {"id":"3","type":"nope","color":"red"},{"id":"4","type":"model"}]]}"#,
        )
        .unwrap();
        let kinds: Vec<_> = s.items().map(|i| i.kind).collect();
        assert_eq!(
            kinds,
            [ItemKind::Separator, ItemKind::FlexSeparator, ItemKind::Unknown, ItemKind::Widget(Widget::Context(context::Kind::Model))]
        );
        assert_eq!(s.lines[0][2].default_color(), "white");
        assert_eq!(s.lines[0][3].default_color(), "cyan");
        assert!(s.items().all(Item::raw_value));
        assert!(s.has(Widget::Context(context::Kind::Model)) && !s.has(Widget::Git(git::Kind::Branch)));
        assert!(!parse(r#"{"lines":[[{"id":"1","type":"model"}]]}"#).unwrap().lines[0][0].raw_value());
        assert!(parse(r#"{"lines":[[{"id":1,"type":"model"}]]}"#).is_err());
    }

    #[test]
    fn codex_lines_validation() {
        let err = |t| parse(t).unwrap_err();
        assert_eq!(
            err(r#"{"codex":{"lines":[[{"id":"a","type":"model"},{"id":"b","type":"x","color":1}]]}}"#),
            "codex.lines[0][1].color: expected string"
        );
        assert_eq!(err(r#"{"codex":{"lines":[]}}"#), "codex.lines: too small");
        assert_eq!(err(r#"{"codex":{"lines":[[{"id":"a"}]]}}"#), "codex.lines[0][0].type: required");
        assert_eq!(err(r#"{"codex":{"lines":5}}"#), "codex.lines: expected array");
        assert_eq!(err(r#"{"codex":[]}"#), "codex: expected object");
        // codex 对象可以没有 lines，其中的未知键忽略
        assert_eq!(parse(r#"{"codex":{"x":1}}"#).unwrap(), Settings::default());
        let s = parse(r#"{"codex":{"lines":[[{"id":"a","type":"run-state","color":"red"}],[]]}}"#).unwrap();
        let lines = s.codex_lines.as_ref().unwrap();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0][0].widget(), Some(Widget::Misc(misc::Kind::RunState)));
        assert_eq!(s.lines, Settings::default().lines);
        // minimalistMode 同样作用于 codex.lines
        let s = parse(r#"{"minimalistMode":true,"codex":{"lines":[[{"id":"a","type":"model"}]]}}"#).unwrap();
        assert!(s.codex_lines.unwrap()[0][0].raw_value());
    }

    #[test]
    fn into_codex_replaces_only_lines() {
        let s = parse(
            r#"{"colorLevel":3,"defaultPadding":" ","powerline":{"enabled":true},
            "lines":[[{"id":"1","type":"version"}]],"codex":{"lines":[[{"id":"a","type":"run-state"}]]}}"#,
        )
        .unwrap();
        let codex_lines = s.codex_lines.clone().unwrap();
        let codex = s.clone().into_codex();
        assert_eq!(codex.lines, codex_lines);
        assert_eq!(codex.codex_lines, None);
        assert_eq!(Settings { lines: s.lines.clone(), codex_lines: s.codex_lines.clone(), ..codex }, s);
        // 没有 codex.lines 时用内置默认行，其他设置不变
        let s = parse(r#"{"colorLevel":1,"lines":[[{"id":"1","type":"version"}]]}"#).unwrap();
        let codex = s.clone().into_codex();
        assert_eq!(codex.lines, codex_default_lines());
        assert_eq!(Settings { lines: s.lines.clone(), ..codex }, s);
    }

    #[test]
    fn codex_default_line() {
        let lines = Settings::default().into_codex().lines;
        assert_eq!(lines.len(), 1);
        let widgets: Vec<(Widget, &str, bool)> =
            lines[0].iter().filter_map(|i| Some((i.widget()?, i.color.as_deref()?, i.raw_value()))).collect();
        use crate::claude::widgets::transcript;
        assert_eq!(
            widgets,
            [
                (Widget::Context(context::Kind::Model), "cyan", true),
                (Widget::Context(context::Kind::ThinkingEffort), "cyan", true),
                (Widget::Git(git::Kind::RootDir), "blue", false),
                (Widget::Context(context::Kind::ContextPercentage), "green", false),
                (Widget::Context(context::Kind::TokensTotal), "yellow", false),
                (Widget::Misc(misc::Kind::RunState), "brightCyan", true),
                (Widget::Transcript(transcript::Kind::OutputSpeed), "brightCyan", true),
                (Widget::Git(git::Kind::Branch), "magenta", false),
                (Widget::Git(git::Kind::Review), "green", false),
            ]
        );
        let separators: Vec<&str> = lines[0].iter().filter(|i| i.is_separator()).filter_map(|i| i.character.as_deref()).collect();
        assert_eq!(separators, [" ", " · ", " · ", " · ", " · ", " · ", " · ", " · "]);
        let review = lines[0].last().unwrap();
        assert!(["hideNoGit", "hideStatus", "hideTitle"].iter().all(|k| review.metadata_flag(k)));
        assert!(lines[0][6].metadata_flag("inverse"));
        // minimalistMode 时默认行也只输出值
        let minimal = parse(r#"{"minimalistMode":true}"#).unwrap().into_codex();
        assert!(minimal.items().filter(|i| !i.is_layout()).all(Item::raw_value));
    }

    #[test]
    fn migrations_in_memory() {
        // v1：去掉 separator（有 defaultSeparator 时）、丢弃 v1 之外的字段
        let s =
            load(r#"{"defaultSeparator":"|","lines":[[{"type":"separator","id":"x"},{"id":"y","type":"model"}]],"minimalistMode":true}"#)
                .unwrap();
        assert_eq!(s.lines.len(), 1);
        assert_eq!(s.lines[0].len(), 1);
        assert_eq!(s.lines[0][0].widget(), Some(Widget::Context(context::Kind::Model)));
        assert!(!s.minimalist_mode);
        assert_eq!(s.default_separator.as_deref(), Some("|"));
        // v1→v2 只保留数组行里带字符串 type 的对象
        let raw: Value = serde_json::from_str(r#"{"lines":[[{"type":"model"},5,{"id":"z"}],{}],"powerline":{}}"#).unwrap();
        let m = migrate_v1_to_v2(raw.as_object().unwrap());
        assert_eq!(m.get("lines").unwrap().as_array().unwrap().len(), 1);
        assert_eq!(m.get("lines").unwrap()[0].as_array().unwrap().len(), 1);
        assert!(!m.contains_key("powerline"));
        // v1 校验失败
        assert!(load(r#"{"colorLevel":9}"#).is_err());
        assert!(load("[]").is_err());
        // v2 → v3 保留全部字段
        let s = load(r#"{"version":2,"minimalistMode":true,"lines":[[{"id":"a","type":"custom-text"}]]}"#).unwrap();
        assert!(s.minimalist_mode);
        // version 为字符串时按 v1 迁移（跳过 v1 校验）
        let s = load(r#"{"version":"3","minimalistMode":true,"lines":[[{"id":"a","type":"model"}]]}"#).unwrap();
        assert!(!s.minimalist_mode);
        // version 为 0：没有对应迁移，原样校验
        assert!(load(r#"{"version":0,"minimalistMode":true}"#).unwrap().minimalist_mode);
    }

    #[test]
    fn load_from_disk() {
        let dir = crate::testing::TempDir::new("settings");
        let missing = load_settings(&dir.join("missing.json"));
        assert_eq!((missing.settings, missing.error), (Settings::default(), None));
        assert!(!dir.join("missing.json").exists());
        let bad = dir.join("bad.json");
        fs::write(&bad, "{").unwrap();
        assert_eq!(load_settings(&bad).error, Some(LoadError::InvalidJson));
        fs::write(&bad, r#"{"version":3,"colorLevel":7}"#).unwrap();
        assert_eq!(load_settings(&bad).error, Some(LoadError::InvalidFormat));
        assert_eq!(load_settings(&dir).error, Some(LoadError::Unreadable));
    }
}
