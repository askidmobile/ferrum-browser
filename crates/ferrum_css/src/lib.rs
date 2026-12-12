//! Scratch-built CSS3 engine for Ferrum Browser.

pub mod parser;
pub mod selector;
pub mod style;
pub mod ua;
pub mod values;

pub use parser::{parse_declarations, parse_stylesheet, Declaration, MediaViewport, Stylesheet};
pub use selector::{
    element_matches_selector, query_selector, query_selector_all, InteractionState, Specificity,
};
pub use style::{
    compute_styles, AlignItems, BgPos, BoxSizing, ClearMode, ComputedStyle, Display, FlexDirection,
    FlexWrap, FloatMode, GridTrack, JustifyContent, ListStyleType, ObjectFit, Position, TextAlign,
    TextTransform, WhiteSpace,
};
pub use values::{BoxShadow, CssColor, LengthVal, LinearGradient, UnitContext};

#[cfg(test)]
mod tests {
    use super::*;
    use ferrum_html::parse_html;

    #[test]
    fn test_css_vars_calc_media_and_query_selector() {
        let html = r#"
        <html><body>
            <div id="wrap" class="container dark-card">
                <ul class="items">
                    <li data-kind="primary">First</li>
                    <li class="active">Second</li>
                    <li>Third</li>
                </ul>
            </div>
        </body></html>"#;
        let css = r#"
        :root {
            --brand: #3b82f6;
            --pad: 20px;
        }
        #wrap.container {
            width: calc(100% - 40px);
            padding: var(--pad);
            background-color: var(--brand);
        }
        @media (min-width: 800px) {
            ul.items > li:nth-child(2n+1) {
                color: rgb(255 64 128 / 100%);
            }
        }
        "#;

        let doc = parse_html(html);
        let sheet = parse_stylesheet(css);
        let styles = compute_styles(
            &doc,
            &[sheet],
            MediaViewport {
                width: 1200.0,
                height: 800.0,
                dark_mode: false,
            },
            &InteractionState::default(),
        );

        let wrap = query_selector(&doc, doc.root(), "#wrap.container")
            .unwrap()
            .expect("Should find #wrap");
        let wrap_st = &styles[&wrap];
        assert_eq!(wrap_st.background_color, CssColor::rgb(59, 130, 246));
        assert_eq!(wrap_st.padding_left, LengthVal::Px(20.0));
        assert_eq!(wrap_st.width.resolve(1000.0), Some(960.0));

        let odd_lis = query_selector_all(&doc, doc.root(), "ul.items > li:nth-child(odd)").unwrap();
        assert_eq!(odd_lis.len(), 2);
        assert_eq!(styles[&odd_lis[0]].color, CssColor::rgb(255, 64, 128));
    }
}
