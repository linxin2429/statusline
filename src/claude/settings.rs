// ccstatusline 配置（settings.json，v3 格式）：校验、默认值与旧版本迁移。迁移只在内存中进行，从不写回文件。

use super::widgets::{Widget, misc};
use serde_json::{Map, Value};
use std::fs;
use std::io;
use std::path::Path;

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
}

fn item(type_name: &str, color: Option<&str>) -> Item {
    Item { kind: ItemKind::parse(type_name), color: color.map(Into::into), ..Item::default() }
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
}

// ---------- 校验 ----------

type Check<T> = Result<T, String>;

fn as_object<'a>(v: &'a Value, path: &str) -> Check<&'a Map<String, Value>> {
    v.as_object().ok_or_else(|| format!("{path}: expected object"))
}

fn as_str<'a>(v: &'a Value, path: &str) -> Check<&'a str> {
    v.as_str().ok_or_else(|| format!("{path}: expected string"))
}

fn as_string(v: &Value, path: &str) -> Check<String> {
    as_str(v, path).map(str::to_string)
}

fn as_bool(v: &Value, path: &str) -> Check<bool> {
    v.as_bool().ok_or_else(|| format!("{path}: expected boolean"))
}

fn as_number(v: &Value, path: &str) -> Check<f64> {
    v.as_f64().filter(|n| n.is_finite()).ok_or_else(|| format!("{path}: expected number"))
}

fn opt<'a, T>(obj: &'a Map<String, Value>, key: &str, f: impl FnOnce(&'a Value, &str) -> Check<T>) -> Check<Option<T>> {
    obj.get(key).map(|v| f(v, key)).transpose()
}

fn parse_item(v: &Value) -> Check<Item> {
    let o = as_object(v, "item")?;
    // id 是 schema 的必填字符串，渲染不使用
    as_str(o.get("id").ok_or("item.id: required")?, "id")?;
    let kind = ItemKind::parse(as_str(o.get("type").ok_or("item.type: required")?, "type")?);
    let dim = opt(o, "dim", |v, p| match v {
        Value::Bool(b) => Ok(Dim::Bool(*b)),
        Value::String(s) if s == "parens" => Ok(Dim::Parens),
        _ => Err(format!("{p}: invalid")),
    })?;
    let merge = opt(o, "merge", |v, p| match v {
        Value::Bool(b) => Ok(Merge::Bool(*b)),
        Value::String(s) if s == "no-padding" => Ok(Merge::NoPadding),
        _ => Err(format!("{p}: invalid")),
    })?;
    let metadata =
        opt(o, "metadata", |v, p| as_object(v, p)?.iter().map(|(k, v)| Ok((k.clone(), as_string(v, k)?))).collect::<Check<Vec<_>>>())?;
    // hide 只存在于 schema，渲染不使用，但类型错误同样让配置无效
    opt(o, "hide", as_bool)?;
    Ok(Item {
        kind,
        color: opt(o, "color", as_string)?,
        background_color: opt(o, "backgroundColor", as_string)?,
        bold: opt(o, "bold", as_bool)?,
        dim,
        character: opt(o, "character", as_string)?,
        raw_value: opt(o, "rawValue", as_bool)?,
        custom_text: opt(o, "customText", as_string)?,
        custom_symbol: opt(o, "customSymbol", as_string)?,
        command_path: opt(o, "commandPath", as_string)?,
        max_width: opt(o, "maxWidth", as_number)?,
        preserve_colors: opt(o, "preserveColors", as_bool)?,
        timeout: opt(o, "timeout", as_number)?,
        merge,
        exclude_from_auto_align: opt(o, "excludeFromAutoAlign", as_bool)?,
        metadata,
    })
}

fn parse_lines(v: &Value, p: &str) -> Check<Vec<Vec<Item>>> {
    let lines = v.as_array().ok_or_else(|| format!("{p}: expected array"))?;
    lines.iter().map(|line| line.as_array().ok_or_else(|| format!("{p}: expected array"))?.iter().map(parse_item).collect()).collect()
}

fn parse_flex_mode(v: &Value, p: &str) -> Check<FlexMode> {
    match v.as_str() {
        Some("full") => Ok(FlexMode::Full),
        Some("full-minus-40") => Ok(FlexMode::FullMinus40),
        Some("full-until-compact") => Ok(FlexMode::FullUntilCompact),
        _ => Err(format!("{p}: invalid enum")),
    }
}

fn parse_color_level(v: &Value, p: &str) -> Check<u8> {
    match v.as_f64() {
        Some(n) if n == 0.0 || n == 1.0 || n == 2.0 || n == 3.0 => Ok(n as u8),
        _ => Err(format!("{p}: invalid literal")),
    }
}

fn ranged(v: &Value, p: &str, min: f64, max: f64) -> Check<f64> {
    let n = as_number(v, p)?;
    if n < min || n > max { Err(format!("{p}: out of range")) } else { Ok(n) }
}

fn string_array(v: &Value, p: &str) -> Check<Vec<String>> {
    v.as_array().ok_or_else(|| format!("{p}: expected array"))?.iter().map(|x| as_string(x, p)).collect()
}

fn parse_powerline(v: &Value, p: &str) -> Check<PowerlineConfig> {
    let o = as_object(v, p)?;
    let d = PowerlineConfig::default();
    Ok(PowerlineConfig {
        enabled: opt(o, "enabled", as_bool)?.unwrap_or(d.enabled),
        separators: opt(o, "separators", string_array)?.unwrap_or(d.separators),
        separator_invert_background: opt(o, "separatorInvertBackground", |v, p| {
            v.as_array().ok_or_else(|| format!("{p}: expected array"))?.iter().map(|x| as_bool(x, p)).collect()
        })?
        .unwrap_or(d.separator_invert_background),
        start_caps: opt(o, "startCaps", string_array)?.unwrap_or_default(),
        end_caps: opt(o, "endCaps", string_array)?.unwrap_or_default(),
        theme: opt(o, "theme", as_string)?,
        auto_align: opt(o, "autoAlign", as_bool)?.unwrap_or(false),
        continue_theme_across_lines: opt(o, "continueThemeAcrossLines", as_bool)?.unwrap_or(false),
    })
}

/// `updatemessage` 与 `installation` 只被原版的 TUI/安装器使用，这里只校验形状（不合法时整份配置无效）
fn check_unused_fields(o: &Map<String, Value>) -> Check<()> {
    opt(o, "updatemessage", |v, p| {
        let u = as_object(v, p)?;
        for (key, check) in
            [("message", Value::is_string as fn(&Value) -> bool), ("remaining", |v: &Value| v.as_f64().is_some_and(f64::is_finite))]
        {
            if let Some(x) = u.get(key)
                && !x.is_null()
                && !check(x)
            {
                return Err(format!("{p}.{key}: invalid"));
            }
        }
        Ok(())
    })?;
    opt(o, "installation", |v, p| {
        let inst = as_object(v, p)?;
        let pm = inst.get("packageManager").map(|v| v.as_str().ok_or_else(|| format!("{p}.packageManager: invalid")));
        match inst.get("method").and_then(Value::as_str) {
            Some("auto-update") => match pm.transpose()? {
                Some("npm" | "bun") => Ok(()),
                _ => Err(format!("{p}.packageManager: invalid")),
            },
            Some("pinned") => opt(inst, "installedVersion", as_string).map(drop),
            Some("self-managed" | "unknown") => match pm.transpose()? {
                None | Some("npm" | "bun" | "unknown") => Ok(()),
                _ => Err(format!("{p}.packageManager: invalid")),
            },
            _ => Err(format!("{p}.method: invalid")),
        }
    })?;
    Ok(())
}

/// v3 schema 校验并填默认值
pub fn parse_settings(v: &Value) -> Check<Settings> {
    let o = as_object(v, "settings")?;
    let d = Settings::default();
    let lines = match o.get("lines") {
        None => d.lines,
        Some(v) => {
            let lines = parse_lines(v, "lines")?;
            if lines.is_empty() {
                return Err("lines: too small".into());
            }
            lines
        }
    };
    opt(o, "version", as_number)?;
    check_unused_fields(o)?;
    let mut settings = Settings {
        lines,
        flex_mode: opt(o, "flexMode", parse_flex_mode)?.unwrap_or(d.flex_mode),
        compact_threshold: opt(o, "compactThreshold", |v, p| ranged(v, p, 1.0, 99.0))?.unwrap_or(d.compact_threshold),
        color_level: opt(o, "colorLevel", parse_color_level)?.unwrap_or(d.color_level),
        default_separator: opt(o, "defaultSeparator", as_string)?,
        default_padding: opt(o, "defaultPadding", as_string)?,
        default_padding_side: opt(o, "defaultPaddingSide", |v, p| match v.as_str() {
            Some("both") => Ok(PaddingSide::Both),
            Some("left") => Ok(PaddingSide::Left),
            Some("right") => Ok(PaddingSide::Right),
            _ => Err(format!("{p}: invalid enum")),
        })?
        .unwrap_or(PaddingSide::Both),
        inherit_separator_colors: opt(o, "inheritSeparatorColors", as_bool)?.unwrap_or(false),
        override_background_color: opt(o, "overrideBackgroundColor", as_string)?,
        override_foreground_color: opt(o, "overrideForegroundColor", as_string)?,
        global_bold: opt(o, "globalBold", as_bool)?.unwrap_or(false),
        git_cache_ttl_seconds: opt(o, "gitCacheTtlSeconds", |v, p| ranged(v, p, 0.0, 60.0))?.unwrap_or(d.git_cache_ttl_seconds),
        minimalist_mode: opt(o, "minimalistMode", as_bool)?.unwrap_or(false),
        powerline: opt(o, "powerline", parse_powerline)?.unwrap_or_default(),
    };
    // minimalistMode：所有 widget 只输出值
    if settings.minimalist_mode {
        settings.lines.iter_mut().flatten().for_each(|item| item.raw_value = Some(true));
    }
    Ok(settings)
}

/// 没有 `version` 键的配置是否符合 v1 格式
fn is_valid_v1(o: &Map<String, Value>) -> bool {
    let check = || -> Check<()> {
        opt(o, "lines", parse_lines)?;
        opt(o, "flexMode", parse_flex_mode)?;
        opt(o, "compactThreshold", as_number)?;
        opt(o, "colorLevel", parse_color_level)?;
        for key in ["defaultSeparator", "defaultPadding", "overrideBackgroundColor", "overrideForegroundColor"] {
            opt(o, key, as_string)?;
        }
        for key in ["inheritSeparatorColors", "globalBold"] {
            opt(o, key, as_bool)?;
        }
        Ok(())
    };
    check().is_ok()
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
    type IsType = fn(&Value) -> bool;
    let rules: [(&str, IsType); 9] = [
        ("flexMode", Value::is_string),
        ("compactThreshold", Value::is_number),
        ("colorLevel", Value::is_number),
        ("defaultSeparator", Value::is_string),
        ("defaultPadding", Value::is_string),
        ("inheritSeparatorColors", Value::is_boolean),
        ("overrideBackgroundColor", Value::is_string),
        ("overrideForegroundColor", Value::is_string),
        ("globalBold", Value::is_boolean),
    ];
    for (key, is_type) in rules {
        if let Some(v) = data.get(key).filter(|v| is_type(v)) {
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
pub fn load_settings(path: &Path) -> Loaded {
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
