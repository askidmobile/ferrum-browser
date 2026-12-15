//! Shared replaced-content sizing for images, canvas and video. Keep
//! fractional CSS coordinates through fitting, then snap the two *edges*
//! to the device grid together. The clip still belongs to the element.
use crate::Rect;
use ferrum_css::{ComputedStyle, ObjectFit};

pub(crate) fn fit(
    style: &ComputedStyle,
    rect: Rect,
    intrinsic: (u32, u32),
    zoom: f32,
    density: f32,
) -> Rect {
    let Rect {
        x,
        y,
        width: w,
        height: h,
    } = rect;
    let iw = intrinsic.0.max(1) as f32;
    let ih = intrinsic.1.max(1) as f32;
    let zoom = zoom.max(0.01);
    let natural = if density.is_finite() && density > 0. {
        zoom / density
    } else {
        zoom
    };
    let contain = (w / iw).min(h / ih);
    let (dw, dh) = if style.object_fit == ObjectFit::Fill {
        (w, h)
    } else {
        let scale = match style.object_fit {
            ObjectFit::Cover => (w / iw).max(h / ih),
            ObjectFit::ScaleDown => natural.min(contain),
            ObjectFit::None => natural,
            _ => contain,
        };
        (iw * scale, ih * scale)
    };
    let offset = |index: usize, free: f32| {
        style.object_position[index]
            .resolve(free / zoom)
            .filter(|n| n.is_finite())
            .map_or(free * 0.5, |n| n * zoom)
    };
    let dx = x + offset(0, w - dw);
    let dy = y + offset(1, h - dh);
    // Transformed content is rasterized in its own reference box. A
    // fractional page offset must not shift or stretch every other image in
    // an equal-width grid when a hover transform creates a local layer.
    let snap = |start: f32, len: f32, origin: f32| {
        let base = if style.transforms.active() {
            origin
        } else {
            0.
        };
        let local = start - base;
        let edge = local.round();
        (base.round() + edge, ((local + len).round() - edge).max(0.))
    };
    let (x, width) = snap(dx, dw, x);
    let (y, height) = snap(dy, dh, y);
    Rect {
        x,
        y,
        width,
        height,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrum_css::{InteractionState, MediaViewport, compute_styles};
    use ferrum_html::parse_html;
    fn style(css: &str) -> ComputedStyle {
        let doc = parse_html(&format!(r#"<img id="i" style="{css}">"#));
        compute_styles(
            &doc,
            &[],
            MediaViewport::default(),
            &InteractionState::default(),
        )[&doc.get_element_by_id("i").unwrap()]
            .clone()
    }
    #[test]
    fn cover_position_and_natural_size_respect_density_and_zoom() {
        let r = Rect {
            x: 10.,
            y: 40.,
            width: 150.,
            height: 100.,
        };
        let b = fit(
            &style("object-fit:cover;object-position:80% 25%"),
            r,
            (600, 200),
            1.,
            1.,
        );
        assert_eq!((b.x, b.y, b.width, b.height), (-110., 40., 300., 100.));
        let b = fit(
            &style("object-fit:none;object-position:bottom 4px right 2px"),
            r,
            (90, 60),
            2.,
            3.,
        );
        assert_eq!((b.x, b.y, b.width, b.height), (96., 92., 60., 40.));
        let b = fit(
            &style("object-fit:scale-down;object-position:right bottom"),
            r,
            (60, 60),
            1.,
            1.,
        );
        assert_eq!((b.x, b.y, b.width, b.height), (100., 80., 60., 60.));
    }
    #[test]
    fn fractional_edges_snap_without_widening_each_item() {
        let r = Rect {
            x: 282.67,
            y: 519.3,
            width: 218.67,
            height: 290.8,
        };
        let b = fit(&style("object-fit:fill"), r, (900, 1200), 1., 1.);
        assert_eq!((b.x, b.y, b.width, b.height), (283., 519., 218., 291.));
    }
    #[test]
    fn equal_transformed_photos_sample_the_same_width_across_fractional_columns() {
        let s = style("object-fit:contain; transform:scale(1.01)");
        let w = 656. / 3.;
        for i in 0..6 {
            let x = 48. + (w + 16.) * i as f32;
            let r = Rect {
                x,
                y: 519.3,
                width: w,
                height: w * 1.33,
            };
            let portrait = fit(&s, r, (900, 1200), 1., 1.);
            let square = fit(&s, r, (800, 800), 1., 1.);
            assert_eq!(
                (portrait.x, portrait.width, portrait.height),
                (x.round(), 218., 291.)
            );
            assert_eq!(
                (square.x, square.width, square.height),
                (x.round(), 219., 219.)
            );
        }
    }
}
