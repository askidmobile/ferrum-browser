//! Scratch-built CSS3 engine for Ferrum Browser.

pub mod container;
pub use container::ContainerType;
pub mod effects;
pub mod gradient;
mod font_features;
pub use font_features::{FontFeatures, FontVariations};
pub mod matrix;
pub mod motion;
pub mod parser;
pub mod registered;
pub mod selector;
pub mod shorthand;
pub mod style;
pub mod timeline;
pub mod transform;
pub mod ua;
pub mod validate;
pub mod values;
pub mod variables;

pub use parser::{
    Declaration, FontFace, ImportRule, MediaViewport, PropertyRule, Stylesheet,
    parse_declarations, parse_property_rule_text, parse_stylesheet,
};
pub use selector::{
    element_matches_selector, query_selector, query_selector_all, InteractionState, Specificity,
};
pub use style::{
    compute_styles, compute_view_transition_styles, ViewTransitionPseudoStyles,
    ViewTransitionStyles, AlignItems, BackgroundLayer, BackgroundLayerImage, BgBox, BgDim, BgPattern, BgPos, BgRepeat, BgSize,
    BoxSizing, BorderStyle, ClearMode, ClipPath, ComputedStyle, Display, FlexDirection, FlexWrap, FloatMode, GridLine,
    GridPlacement, GridTrack, IntrinsicSize, JustifyContent, ListStyleType, ObjectFit, PointerEvents, Position,
    ReadingFlow, SizingFunctions, TextAlign, TextTransform, UnicodeBidi, VerticalAlign, WhiteSpace,
    WordBreak, OverflowWrap, Hyphens, LineBreak, WritingMode, TextOrientation,
    ScrollSnapAxis, SnapStrictness, ScrollSnapType, ScrollSnapAlign, OverscrollBehavior,
};
pub use validate::{
    eval_supports_condition, eval_supports_declaration, eval_supports_single_arg,
    is_supported_css_property, validate_property_value,
};
pub use values::{BoxShadow, CssColor, LengthVal, LinearGradient, UnitContext};

#[cfg(test)]
mod tests {
    use super::*;
    use ferrum_html::parse_html;

    #[test]
    fn scope_limits_exclude_the_boundary_and_subtree_but_allow_new_roots() {
        let doc = parse_html(r#"<body>
            <div class="area" id="outer">
              <div class="target" id="before"></div>
              <div class="target limit" id="boundary">
                <div class="target" id="inside"></div>
                <div class="area"><div class="target" id="nested"></div></div>
              </div>
              <div class="target" id="after"></div>
            </div>
            <div class="target" id="outside"></div>
        </body>"#);
        let sheet = parse_stylesheet(r#"
            .target { width:11px }
            @scope (.area) to (.limit, .other) {
                :scope { height:37px }
                .target { width:51px }
            }
            @scope (.area) to (:scope > .limit) { .target { height:73px } }
            @scope (.area) to (.limit) extra { .target { width:99px } }
        "#);
        let styles = compute_styles(&doc, &[sheet], MediaViewport::default(), &InteractionState::default());
        let style = |id| &styles[&doc.get_element_by_id(id).unwrap()];
        assert_eq!(style("outer").height, LengthVal::Px(37.));
        for id in ["before", "after", "nested"] {
            assert_eq!(style(id).width, LengthVal::Px(51.), "{id}");
            assert_eq!(style(id).height, LengthVal::Px(73.), "{id}");
        }
        for id in ["outside", "boundary", "inside"] {
            assert_eq!(style(id).width, LengthVal::Px(11.), "{id}");
            assert_ne!(style(id).height, LengthVal::Px(73.), "{id}");
        }
    }

    #[test]
    fn scope_limit_is_evaluated_for_each_matching_root() {
        let doc = parse_html(r#"<body>
            <div class="area"><section class="area">
              <div class="limit target" id="boundary"><div class="target" id="item"></div></div>
            </section></div>
            <div class="area"><div class="limit"><section class="area">
              <div class="limit"><div class="target" id="both"></div></div>
            </section></div></div>
            <div class="area"><div class="limit"><div class="target" id="single"></div></div></div>
        </body>"#);
        let sheet = parse_stylesheet(r#"
            .target { width:11px; height:12px }
            @scope (.area) to (:scope > .limit) { .target { width:51px } }
            @scope (.area) to (.limit) { .target { height:52px } }
        "#);
        let styles = compute_styles(&doc, &[sheet], MediaViewport::default(), &InteractionState::default());
        for (id, width) in [("item", 51.), ("boundary", 51.), ("both", 11.), ("single", 11.)] {
            let style = &styles[&doc.get_element_by_id(id).unwrap()];
            assert_eq!(style.width, LengthVal::Px(width), "{id}");
            assert_eq!(style.height, LengthVal::Px(12.), "{id}");
        }
    }

    #[test]
    fn scope_selector_and_limit_must_match_the_same_root() {
        let doc = parse_html(r#"<body><div class="area">
            <section class="area"><div class="limit"><div id="item"></div></div></section>
        </div></body>"#);
        for (selector, expected) in [
            ("#item", 51.),
            (":scope > .limit > #item", 11.),
            ("& > .limit > #item", 11.),
            ("> .limit > #item", 11.),
            (":scope > section > .limit > #item", 51.),
            ("& > section > .limit > #item", 51.),
        ] {
            let sheet = parse_stylesheet(&format!(
                "#item{{width:11px}} @scope (.area, .other) to (:scope > .limit) {{ {selector} {{width:51px}} }}"
            ));
            let styles = compute_styles(&doc, &[sheet], MediaViewport::default(), &InteractionState::default());
            assert_eq!(styles[&doc.get_element_by_id("item").unwrap()].width,
                       LengthVal::Px(expected), "{selector}");
        }
    }

    #[test]
    fn nested_scope_limits_preserve_the_chain_of_matching_roots() {
        let doc = parse_html(r#"<body><main>
            <section><div id="ok"></div><div class="inner-stop"><div id="inner"></div></div></section>
            <div class="outer-stop"><section><div id="outer"></div></section></div>
        </main><section><div id="outside"></div></section></body>"#);
        let sheet = parse_stylesheet(r#"
            div { width:11px }
            @scope (main) to (.outer-stop) {
                @scope (section) to (.inner-stop) { div { width:51px } }
            }
        "#);
        let styles = compute_styles(&doc, &[sheet], MediaViewport::default(), &InteractionState::default());
        for (id, expected) in [("ok", 51.), ("inner", 11.), ("outer", 11.), ("outside", 11.)] {
            assert_eq!(styles[&doc.get_element_by_id(id).unwrap()].width, LengthVal::Px(expected), "{id}");
        }
    }

    #[test]
    fn mixed_currentcolor_uses_final_foreground_for_borders_and_backgrounds() {
        let doc = parse_html(r#"<body style="color:red">
            <div id="early"></div><div id="late"></div><div id="layered"></div>
            <div id="inline" style="color:lime"></div><div id="inherited"></div>
            <div id="self"></div><div id="pseudo"></div><div id="reset"></div>
        </body>"#);
        let sheet = parse_stylesheet(r#"
            @layer base, app;
            @layer base { #layered { color:lime } }
            @layer app { #layered { color:red; color:revert-layer } }
            div {
                --mix: color-mix(in srgb, currentColor, blue);
                border:1px solid; border-color:color-mix(in srgb,currentColor,blue);
                background-color:var(--mix)
            }
            #early { color:lime; border-color:var(--mix); background-color:var(--mix) }
            #late { border:1px solid; border-color:color-mix(in srgb,currentColor,blue);
                    background-color:var(--mix); color:lime }
            #inherited { color:blue; color:currentColor }
            #self { color:lime; color:color-mix(in srgb, currentColor, blue) }
            #pseudo::before {
                content:"x"; border:1px solid color-mix(in srgb,currentColor,blue);
                background:color-mix(in srgb,currentColor,blue); color:lime
            }
            #pseudo::after {
                content:"y"; position:absolute;
                background-color:var(--mix); color:lime
            }
            #reset {
                color:blue; all:unset; background:var(--mix);
                border:1px solid var(--mix); color:lime !important
            }
        "#);
        let styles = compute_styles(&doc, &[sheet], MediaViewport::default(), &InteractionState::default());
        let style = |id| &styles[&doc.get_element_by_id(id).unwrap()];
        for id in ["early", "late", "layered", "inline", "reset", "pseudo"] {
            let target = if id == "pseudo" { style(id).before_block.as_deref().unwrap() } else { style(id) };
            assert_eq!(target.color, CssColor::rgb(0, 255, 0), "{id}");
            assert_eq!(target.border_top_color, CssColor::rgb(0, 128, 128), "border {id}");
            assert_eq!(target.background_color, CssColor::rgb(0, 128, 128), "background {id}");
        }
        assert_eq!(style("inherited").color, CssColor::rgb(255, 0, 0));
        let after = style("pseudo").after_positioned.as_deref().unwrap();
        assert_eq!(after.color, CssColor::rgb(0, 255, 0));
        assert_eq!(after.background_color, CssColor::rgb(0, 128, 128));
        assert_eq!(style("inherited").background_color, CssColor::rgb(128, 0, 128));
        assert_eq!(style("self").color, CssColor::rgb(128, 0, 128));
        assert_eq!(style("self").border_top_color, CssColor::rgb(64, 0, 192));
    }

    #[test]
    fn implicit_scope_limits_cannot_borrow_ancestors_above_the_root() {
        let doc = parse_html(r#"<body class="outside">
          <section class="area">
            <div class="limit"><div id="outer" class="target"></div></div>
            <div class="outside"><div class="limit"><div id="inner" class="target"></div></div></div>
            <div class="other"><div id="other" class="target"></div></div>
          </section>
        </body>"#);
        for (stop, outer) in [
            (".outside .limit", 51.),
            (":scope .outside .limit", 51.),
            ("& .outside .limit", 51.),
            (".outside :scope .limit", 11.),
            (".outside & .limit", 11.),
        ] {
            let sheet = parse_stylesheet(&format!(
                ".target{{width:11px}} @scope (.area) to ({stop}, > .other) {{ .target{{width:51px}} }}"
            ));
            let styles = compute_styles(&doc, &[sheet], MediaViewport::default(), &InteractionState::default());
            for (id, expected) in [("outer", outer), ("inner", 11.), ("other", 11.)] {
                let style = &styles[&doc.get_element_by_id(id).unwrap()];
                assert_eq!(style.width, LengthVal::Px(expected), "{stop} at {id}");
            }
        }
    }

    #[test]
    fn import_at_eof_uses_the_same_rules_as_a_semicolon() {
        for css in [
            r#"@import url("theme.css")"#,
            "\n@import 'first.css'; @import 'theme.css' layer(theme) screen\n",
            "@import 'theme.css' supports(display: unsupported)",
            "body {} @import 'late.css'",
            "@import url(",
        ] {
            let sheet = parse_stylesheet(css);
            let terminated = parse_stylesheet(&format!("{css};"));
            assert_eq!(sheet.imports, terminated.imports, "{css}");
            assert_eq!(sheet.import_rules, terminated.import_rules, "{css}");
        }
    }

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
                reduced_motion: false,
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

    #[test]
    fn test_css_nesting_urls_image_set_multilayer_auto_fit_and_appearance() {
        let html = r#"
        <html><body>
            <div class="grid">
                <button class="tile selected">
                    <input class="chk" type="checkbox">
                </button>
            </div>
            <section class="scoped"><span class="inner">x</span></section>
        </body></html>"#;
        let css = r#"
        .grid {
            display: grid;
            grid-template-columns: repeat(auto-fit, 80px);
            & > .tile {
                width: 80px;
                background-image:
                    url("data:image/svg+xml,<svg><g transform='scale(1)'/></svg>"),
                    image-set("tile.avif" type("image/avif") 1x, "tile.webp" 1x, "tile@2x.webp" 2x);
                background-size: 20px 20px, cover;
                &.selected {
                    border-color: rgb(37, 99, 235);
                }
                &::before {
                    content: url("check(1).svg");
                    display: block;
                }
            }
            @media (min-width: 600px) {
                gap: 6px;
            }
        }
        .chk {
            appearance: none;
            grid-template-columns: repeat(auto-fill, minmax(calc(50px + 10px), 1fr));
        }
        @scope (.scoped) {
            :scope { padding: 12px; }
            .inner { color: rgb(16, 185, 129); }
        }
        "#;
        let doc = parse_html(html);
        let sheet = parse_stylesheet(css);
        let styles = compute_styles(
            &doc,
            &[sheet],
            MediaViewport {
                width: 1000.0,
                height: 700.0,
                dark_mode: false,
                reduced_motion: false,
            },
            &InteractionState::default(),
        );
        let grid = query_selector(&doc, doc.root(), ".grid").unwrap().unwrap();
        assert_eq!(styles[&grid].grid_auto_fit_min, Some(80.0));
        assert_eq!(styles[&grid].column_gap, 6.0);

        let tile = query_selector(&doc, doc.root(), ".tile").unwrap().unwrap();
        let tile_st = &styles[&tile];
        assert_eq!(tile_st.width, LengthVal::Px(80.0));
        assert_eq!(tile_st.border_top_color, CssColor::rgb(37, 99, 235));
        assert_eq!(
            tile_st.background_image_urls(),
            vec![
                "data:image/svg+xml,<svg><g transform='scale(1)'/></svg>",
                "tile.webp"
            ]
        );
        assert_eq!(tile_st.background_layers.len(), 2);
        assert_eq!(tile_st.background_layers[1].size, BgSize::Cover);
        assert_eq!(
            tile_st
                .before_block
                .as_deref()
                .and_then(|b| b.content_url.as_deref()),
            Some("check(1).svg")
        );

        let chk = query_selector(&doc, doc.root(), ".chk").unwrap().unwrap();
        assert!(styles[&chk].appearance_none);
        assert_eq!(styles[&chk].grid_auto_fit_min, Some(60.0));

        let scoped = query_selector(&doc, doc.root(), ".scoped").unwrap().unwrap();
        let inner = query_selector(&doc, doc.root(), ".inner").unwrap().unwrap();
        assert_eq!(styles[&scoped].padding_top, LengthVal::Px(12.0));
        assert_eq!(styles[&inner].color, CssColor::rgb(16, 185, 129));
    }

    #[test]
    fn test_wave3_css_escapes_vars_dialog_dir_forgiving_accent_and_clip() {
        let mut doc = parse_html(
            r#"<html dir="ltr"><body>
                <div class="holder" style="--col: 2; --row: 1; --img: 'https://a.test/s.png'; accent-color: #16a34a;">
                    <div id="sprite" class="sprite"></div>
                    <div id="hexsvg" class="hexsvg"></div>
                    <input id="cb" type="checkbox">
                    <div id="sr" class="sr">hidden</div>
                </div>
                <div dir="rtl"><span id="rtl_el" class="dir-check"></span></div>
                <dialog id="dlg_closed"></dialog>
                <dialog id="dlg_open" open></dialog>
                <dialog id="dlg_modal"></dialog>
                <div id="pop" popover></div>
                <div id="ig" style="display:inline-grid; inset-inline: 10px 20px; inset-block: 5px 15px;"></div>
            </body></html>"#,
        );
        let dlg_modal = doc.get_element_by_id("dlg_modal").unwrap();
        doc.show_modal_dialog(dlg_modal);

        let css = r#"
            @charset "utf-8";
            .sprite {
                background-image: url(VAR(--img));
                background-position: calc(var(--col) * -100px) calc(var(--row) * -100px);
            }
            .hexsvg {
                background-image: url("data:image/svg+xml,\3c svg xmlns=\22 http://www.w3.org/2000/svg\22 \3e \3c /svg\3e ");
            }
            .hexsvg::before {
                --ico: url(data:image/svg+xml,\3c svg\3e \3c /svg\3e );
                content: var(--ico);
            }
            .sr {
                position: absolute;
                clip: rect(0, 0, 0, 0);
                clip-path: inset(50%);
            }
            :is(.dir-check, :not()):dir(rtl) { color: #ff0000; }
            :where(.dir-check, [bad=]):dir(ltr) { color: #00ff00; }
            :-webkit-any(#cb):defined { opacity: 0.5; }
        "#;
        let sheet = parse_stylesheet(css);
        assert!(
            sheet.imports.is_empty(),
            "@charset must never be treated as @import: {:?}",
            sheet.imports
        );
        let styles = compute_styles(
            &doc,
            &[sheet],
            MediaViewport {
                width: 1000.0,
                height: 700.0,
                dark_mode: false,
                reduced_motion: false,
            },
            &InteractionState::default(),
        );

        let sprite = doc.get_element_by_id("sprite").unwrap();
        assert_eq!(styles[&sprite].background_image_urls(), vec!["https://a.test/s.png"]);
        assert_eq!(styles[&sprite].background_pos_x, BgPos::Px(-200.0));
        assert_eq!(styles[&sprite].background_pos_y, BgPos::Px(-100.0));

        let hexsvg = doc.get_element_by_id("hexsvg").unwrap();
        assert_eq!(
            styles[&hexsvg].background_image_urls(),
            vec![r#"data:image/svg+xml,<svg xmlns="http://www.w3.org/2000/svg"></svg>"#]
        );
        assert_eq!(
            styles[&hexsvg]
                .before_block
                .as_deref()
                .and_then(|b| b.content_url.as_deref()),
            Some("data:image/svg+xml,<svg></svg>")
        );

        let cb = doc.get_element_by_id("cb").unwrap();
        assert_eq!(styles[&cb].accent_color, Some(CssColor::rgb(0x16, 0xa3, 0x4a)));
        assert!((styles[&cb].opacity - 0.5).abs() < 1e-4);

        let sr = doc.get_element_by_id("sr").unwrap();
        assert!(styles[&sr].clip_rect.is_some());
        assert!(styles[&sr].clip_inset.is_some());

        let rtl = doc.get_element_by_id("rtl_el").unwrap();
        assert_eq!(styles[&rtl].color, CssColor::rgb(255, 0, 0));

        let dlg_closed = doc.get_element_by_id("dlg_closed").unwrap();
        assert_eq!(styles[&dlg_closed].display, Display::None);
        let dlg_open = doc.get_element_by_id("dlg_open").unwrap();
        assert_eq!(styles[&dlg_open].display, Display::Block);
        assert_eq!(styles[&dlg_open].position, Position::Absolute);
        assert_eq!(styles[&dlg_open].width_intrinsic, IntrinsicSize::FitContent);
        assert_eq!(styles[&dlg_open].height_intrinsic, IntrinsicSize::FitContent);
        assert_eq!(styles[&dlg_modal].display, Display::Block);
        assert_eq!(styles[&dlg_modal].position, Position::Fixed);

        let pop = doc.get_element_by_id("pop").unwrap();
        assert_eq!(styles[&pop].display, Display::None);

        let ig = doc.get_element_by_id("ig").unwrap();
        assert_eq!(styles[&ig].display, Display::InlineGrid);
        assert_eq!(styles[&ig].left, LengthVal::Px(10.0));
        assert_eq!(styles[&ig].right, LengthVal::Px(20.0));
        assert_eq!(styles[&ig].top, LengthVal::Px(5.0));
        assert_eq!(styles[&ig].bottom, LengthVal::Px(15.0));
    }
}
