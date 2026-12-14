// 渲染核心自带的 widget：custom-text、custom-symbol。separator 与 flex-separator 由渲染器直接处理。

use crate::claude::context::{RenderContext, WidgetResult};
use crate::claude::settings::Item;

pub fn render(item: &Item, _ctx: &RenderContext) -> WidgetResult {
    Ok(match item.widget_type.as_str() {
        "custom-text" => item.custom_text.clone().unwrap_or_default(),
        "custom-symbol" => item.custom_symbol.clone().unwrap_or_default(),
        other => unreachable!("basic 组不含类型 {other}"),
    })
}

#[cfg(test)]
mod tests {
    use crate::claude::widgets::testing::{Fixture, item};

    #[test]
    fn custom_text_and_symbol() {
        let f = Fixture::new("{}");
        let ctx = f.ctx();
        assert_eq!(crate::claude::widgets::render(&item(r#"{"type":"custom-text","customText":"hi"}"#), &ctx).unwrap(), "hi");
        assert_eq!(crate::claude::widgets::render(&item(r#"{"type":"custom-symbol","customSymbol":"★"}"#), &ctx).unwrap(), "★");
        assert_eq!(crate::claude::widgets::render(&item(r#"{"type":"custom-text"}"#), &ctx).unwrap(), "");
    }
}
