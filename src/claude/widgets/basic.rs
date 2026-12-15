// 渲染核心自带的 widget：custom-text、custom-symbol。separator 与 flex-separator 由渲染器直接处理。

use crate::claude::context::{RenderContext, RenderError};
use crate::claude::settings::Item;

kinds! {
    pub enum Kind {
        CustomText = "custom-text", "white";
        CustomSymbol = "custom-symbol", "white";
    }
}

pub fn render(kind: Kind, item: &Item, _ctx: &RenderContext) -> Result<Option<String>, RenderError> {
    Ok(match kind {
        Kind::CustomText => item.custom_text.clone(),
        Kind::CustomSymbol => item.custom_symbol.clone(),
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
