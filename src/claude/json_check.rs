// 配置与 stdin JSON 的结构校验原语。错误信息带完整 JSON 路径，如 `lines[1][2].color: expected string`；
// 路径是指向栈上父节点的链，只在出错时格式化。

use serde_json::{Map, Value};
use std::fmt;

pub type Check<T> = Result<T, String>;

/// 值在 JSON 文档中的位置
#[derive(Clone, Copy)]
pub enum Path<'a> {
    /// 文档本身；名字只出现在根节点自身的错误里，子路径从第一层键开始（配置：`lines[1][2].color`）
    Root(&'a str),
    /// 文档本身；子路径也以名字开头（stdin：`status.cwd`）
    NamedRoot(&'a str),
    Key(&'a Path<'a>, &'a str),
    Index(&'a Path<'a>, usize),
}

impl fmt::Display for Path<'_> {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Path::Root(name) | Path::NamedRoot(name) => f.write_str(name),
            Path::Key(Path::Root(_), key) => f.write_str(key),
            Path::Key(parent, key) => write!(f, "{parent}.{key}"),
            Path::Index(parent, i) => write!(f, "{parent}[{i}]"),
        }
    }
}

/// `<路径>: <原因>`
pub fn fail(path: &Path, reason: &str) -> String {
    format!("{path}: {reason}")
}

/// `<路径>: expected <类型>`
pub fn expected(path: &Path, kind: &str) -> String {
    format!("{path}: expected {kind}")
}

pub fn object<'v>(v: &'v Value, path: &Path) -> Check<&'v Map<String, Value>> {
    v.as_object().ok_or_else(|| expected(path, "object"))
}

pub fn string<'v>(v: &'v Value, path: &Path) -> Check<&'v str> {
    v.as_str().ok_or_else(|| expected(path, "string"))
}

pub fn boolean(v: &Value, path: &Path) -> Check<bool> {
    v.as_bool().ok_or_else(|| expected(path, "boolean"))
}

pub fn finite_number(v: &Value, path: &Path) -> Check<f64> {
    v.as_f64().filter(|n| n.is_finite()).ok_or_else(|| expected(path, "number"))
}

/// 数组，逐项校验（元素路径为 `<路径>[i]`）
pub fn array_of<'v, T>(v: &'v Value, path: &Path, mut f: impl FnMut(&'v Value, &Path) -> Check<T>) -> Check<Vec<T>> {
    let items = v.as_array().ok_or_else(|| expected(path, "array"))?;
    items.iter().enumerate().map(|(i, x)| f(x, &Path::Index(path, i))).collect()
}

/// 已确认是对象的值，按键取子值并校验（子路径为 `<路径>.<键>`）
pub struct Obj<'a> {
    pub map: &'a Map<String, Value>,
    pub path: Path<'a>,
}

impl<'a> Obj<'a> {
    pub fn new(v: &'a Value, path: Path<'a>) -> Check<Self> {
        Ok(Obj { map: object(v, &path)?, path })
    }

    /// 可缺省的键：存在时校验
    pub fn opt<T>(&self, key: &str, f: impl FnOnce(&'a Value, &Path) -> Check<T>) -> Check<Option<T>> {
        self.map.get(key).map(|v| f(v, &Path::Key(&self.path, key))).transpose()
    }

    /// 必填的键
    pub fn req<T>(&self, key: &str, f: impl FnOnce(&'a Value, &Path) -> Check<T>) -> Check<T> {
        let path = Path::Key(&self.path, key);
        f(self.map.get(key).ok_or_else(|| fail(&path, "required"))?, &path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn paths_in_errors() {
        let v = json!({"lines": [[], [{"a": 1}, {"color": 5}]], "n": "x"});
        let root = Obj::new(&v, Path::Root("settings")).unwrap();
        let err = root
            .opt("lines", |v, p| array_of(v, p, |line, p| array_of(line, p, |it, p| Obj::new(it, *p)?.opt("color", boolean))))
            .unwrap_err();
        assert_eq!(err, "lines[1][1].color: expected boolean");
        assert_eq!(root.opt("n", finite_number).unwrap_err(), "n: expected number");
        assert_eq!(root.req("missing", boolean).unwrap_err(), "missing: required");
        assert_eq!(root.opt("absent", boolean), Ok(None));
        assert_eq!(Obj::new(&json!([]), Path::Root("settings")).err().unwrap(), "settings: expected object");
        let status = Obj::new(&v, Path::NamedRoot("status")).unwrap();
        assert_eq!(status.opt("n", finite_number).unwrap_err(), "status.n: expected number");
    }
}
