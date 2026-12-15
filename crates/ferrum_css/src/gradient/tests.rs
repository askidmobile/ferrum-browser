use super::*;
fn gradient(s: &str) -> Resolved {
    parse_layers(s, CssColor::WHITE, false, UnitContext::default()).unwrap()[0].resolve(100., 50.)
}
#[test]
fn gradient_endpoints_depend_on_the_box_and_double_stops_are_hard_edges() {
    let g = gradient("linear-gradient(to bottom right, black, white)");
    assert_eq!(g.sample(0., 0.), CssColor::BLACK);
    assert_eq!(g.sample(100., 50.), CssColor::WHITE);
    for (x, y) in [(100., 0.), (0., 50.)] {
        assert!((127..=128).contains(&g.sample(x, y).r));
    }
    let g = gradient("linear-gradient(90deg, red 0 40%, blue 40% 100%)");
    assert_eq!(g.sample(39.9, 12.).r, 255);
    assert_eq!(g.sample(40., 12.).b, 255);
    assert!(!g.varies_y());
}

#[test]
fn stop_fixup_and_premultiplied_interpolation() {
    let g = gradient("linear-gradient(to right,red 20%,white,blue 60px,green 50px,transparent)");
    assert_eq!(g.sample(40., 0.), CssColor::WHITE);
    assert_eq!(g.sample(60., 0.), CssColor::rgb(0, 128, 0));
    assert_eq!(g.sample(80., 0.), CssColor::rgba(0, 128, 0, 128));
    let g = gradient("linear-gradient(to right,black,25%,white)");
    assert_eq!(g.sample(25., 0.), CssColor::rgb(128, 128, 128));
}
#[test]
fn ellipse_percent_radii_and_offset_center() {
    let g = gradient("radial-gradient(80% 50% at 15% 20%, #336ef3 0, rgba(0 0 0 / 0%) 50%)");
    let mut color = CssColor::rgb(51, 110, 243);
    assert_eq!(g.sample(15., 10.), color);
    color.a = 128;
    assert_eq!(g.sample(35., 10.), color);
    assert_eq!(g.sample(15., 16.25), color);
    let g = gradient("radial-gradient(circle closest-side at left 10px,white,blue)");
    assert_eq!(g.sample(10., 10.).b, 255);
    let g = gradient("radial-gradient(circle farthest-side at 25% center, black, white)");
    assert_eq!(g.sample(100., 25.), CssColor::WHITE);
}
#[test]
fn angles_repetition_and_layers() {
    let g = gradient(
        "repeating-conic-gradient(from 90deg at center,blue 0deg 45deg,red 45deg 0.25turn)",
    );
    for (x, y) in [(60., 26.), (40., 24.), (49., 35.)] {
        assert_eq!(g.sample(x, y).b, 255);
    }
    assert_eq!(g.sample(60., 24.).r, 255);
    let g = gradient("repeating-linear-gradient(to right,#fff 20px, #000 30px)");
    assert_eq!(g.sample(5., 1.), g.sample(25., 1.));
    let g = gradient("repeating-radial-gradient(black 0px, white 0px)");
    assert_eq!(g.solid().unwrap(), CssColor::rgb(128, 128, 128));
    let gs = parse_layers(
        "radial-gradient(circle, transparent, navy),linear-gradient(red,black)",
        CssColor::BLACK,
        false,
        UnitContext::default(),
    )
    .unwrap();
    assert_eq!(gs.len(), 2);
}
#[test]
fn rejects_invalid_and_ignores_quoted_data() {
    for s in [
        "radial-gradient(ellipse 10px,black,red)",
        "linear-gradient(30%,red,black)",
        "conic-gradient(red 10px,blue)",
        "url('linear-gradient(red,blue)')",
        "linear-gradient(white,,black)",
        "linear-gradient(black,white,20%)",
    ] {
        assert!(
            parse_layers(s, CssColor::BLACK, false, UnitContext::default()).is_none(),
            "{s}"
        );
    }
}
