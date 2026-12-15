//! Timing functions and values shared by declarative CSS animations and
//! scripted keyframe effects. Lengths keep their percentage component until
//! the layout engine knows the actual containing box.
use crate::values::{parse_color, parse_length, split_top_level_commas};
use crate::{ComputedStyle, CssColor, LengthVal, UnitContext};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Easing {
    #[default]
    Linear,
    Bezier(f64, f64, f64, f64),
    Steps(u32, bool),
}
impl Easing {
    pub fn parse(value: &str) -> Option<Self> {
        let s = value.trim().to_ascii_lowercase();
        Some(match s.as_str() {
            "linear" => Self::Linear,
            "ease" => Self::Bezier(0.25, 0.1, 0.25, 1.),
            "ease-in" => Self::Bezier(0.42, 0., 1., 1.),
            "ease-out" => Self::Bezier(0., 0., 0.58, 1.),
            "ease-in-out" => Self::Bezier(0.42, 0., 0.58, 1.),
            "step-start" => Self::Steps(1, true),
            "step-end" => Self::Steps(1, false),
            _ => {
                let (name, args) = s.strip_suffix(')')?.split_once('(')?;
                let args = split_top_level_commas(args);
                match (name, args.as_slice()) {
                    ("cubic-bezier", [a, b, c, d]) => {
                        let (a, b, c, d) = (
                            a.trim().parse::<f64>().ok()?,
                            b.trim().parse::<f64>().ok()?,
                            c.trim().parse::<f64>().ok()?,
                            d.trim().parse::<f64>().ok()?,
                        );
                        if !(0.0..=1.).contains(&a)
                            || !(0.0..=1.).contains(&c)
                            || !b.is_finite()
                            || !d.is_finite()
                        {
                            return None;
                        }
                        Self::Bezier(a, b, c, d)
                    }
                    ("steps", [n]) | ("steps", [n, _]) => {
                        let n = n.trim().parse::<u32>().ok()?;
                        if n == 0 {
                            return None;
                        }
                        let start = match args.get(1).map(|x| x.trim()).unwrap_or("end") {
                            "jump-start" | "start" => true,
                            "jump-end" | "end" => false,
                            _ => return None,
                        };
                        Self::Steps(n, start)
                    }
                    _ => return None,
                }
            }
        })
    }
    pub fn at(self, x: f64) -> f64 {
        match self {
            Self::Linear => x,
            Self::Steps(n, start) => {
                ((x * n as f64).floor() + u8::from(start) as f64).clamp(0., n as f64) / n as f64
            }
            Self::Bezier(a, b, c, d) => {
                if x <= 0. || x >= 1. {
                    return x;
                }
                let curve =
                    |v: f64, p: f64, q: f64| 3. * v * (1. - v) * ((1. - v) * p + v * q) + v * v * v;
                let (mut lo, mut hi) = (0., 1.);
                for _ in 0..22 {
                    let mid = (lo + hi) * 0.5;
                    if curve(mid, a, c) < x {
                        lo = mid;
                    } else {
                        hi = mid;
                    }
                }
                curve((lo + hi) * 0.5, b, d)
            }
        }
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct Timing {
    pub delay: f64,
    pub duration: f64,
    pub end_delay: f64,
    pub iterations: f64,
    pub iteration_start: f64,
    pub fill: String,
    pub direction: String,
    pub easing: String,
}
impl Default for Timing {
    fn default() -> Self {
        Self {
            delay: 0.,
            duration: 0.,
            end_delay: 0.,
            iterations: 1.,
            iteration_start: 0.,
            fill: "auto".into(),
            direction: "normal".into(),
            easing: "linear".into(),
        }
    }
}
impl Timing {
    pub fn active(&self) -> f64 {
        if self.duration == 0. || self.iterations == 0. {
            0.
        } else {
            self.duration * self.iterations
        }
    }
    pub fn end(&self) -> f64 {
        (self.delay + self.active() + self.end_delay).max(0.)
    }
    pub fn sample(&self, time: f64) -> Option<(f64, f64)> {
        let active = self.active();
        let before = time < self.delay.min(self.end()).max(0.);
        let after = time >= (self.delay + active).min(self.end()).max(0.);
        if before && self.fill != "backwards" && self.fill != "both"
            || after && self.fill != "forwards" && self.fill != "both"
        {
            return None;
        }
        let pos = if self.duration == 0. {
            if before { 0. } else { self.iterations }
        } else {
            (time - self.delay).clamp(0., active) / self.duration
        };
        let fraction = pos + self.iteration_start;
        let mut i = fraction.floor();
        let mut p = fraction - i;
        if pos >= self.iterations && p == 0. && self.iterations != 0. {
            i -= 1.;
            p = 1.;
        }
        if !p.is_finite() {
            p = 1.;
        }
        let reverse = match self.direction.as_str() {
            "reverse" => true,
            "alternate" => i % 2. == 1.,
            "alternate-reverse" => i % 2. == 0.,
            _ => false,
        };
        if reverse {
            p = 1. - p;
        }
        Some((Easing::parse(&self.easing).unwrap_or_default().at(p), i))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    pub offset: f64,
    pub easing: String,
    pub values: Vec<(String, String)>,
}
impl Frame {
    pub fn new(offset: f64) -> Self {
        Self {
            offset,
            easing: "linear".into(),
            values: Vec::new(),
        }
    }
}
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Scalar(f32),
    Color(CssColor),
    Length(LengthVal),
    Transform(crate::transform::List),
    Hidden(bool),
}
fn mix(a: f32, b: f32, p: f32) -> f32 {
    a + (b - a) * p
}
pub(crate) fn length(a: LengthVal, b: LengthVal, p: f32) -> LengthVal {
    let parts = |v| match v {
        LengthVal::Px(x) => Some((x, 0.)),
        LengthVal::Percent(y) => Some((0., y)),
        LengthVal::Calc { px, percent } => Some((px, percent)),
        _ => None,
    };
    match (parts(a.clone()), parts(b.clone())) {
        (Some((x, y)), Some((u, v))) => {
            let (px, percent) = (mix(x, u, p), mix(y, v, p));
            if percent == 0. {
                LengthVal::Px(px)
            } else if px == 0. {
                LengthVal::Percent(percent)
            } else {
                LengthVal::Calc { px, percent }
            }
        }
        _ => {
            if p < 0.5 {
                a
            } else {
                b
            }
        }
    }
}
fn color(a: CssColor, b: CssColor, p: f32) -> CssColor {
    // Premultiplied components avoid a dark fringe on transparent endpoints.
    let alpha = mix(a.a as f32, b.a as f32, p);
    if alpha <= 0. {
        return CssColor::TRANSPARENT;
    }
    let c =
        |x: u8, y: u8| (mix(x as f32 * a.a as f32, y as f32 * b.a as f32, p) / alpha).round() as u8;
    CssColor::rgba(c(a.r, b.r), c(a.g, b.g), c(a.b, b.b), alpha.round() as u8)
}
macro_rules! lengths {
    ($name:expr,$s:expr,$bind:ident,$body:expr,$other:expr,$($borrow:tt)*)=>{{
        let $bind=match $name {
            "width"=>$($borrow)* $s.width,"height"=>$($borrow)* $s.height,
            "min-width"=>$($borrow)* $s.min_width, "max-width"=>$($borrow)* $s.max_width,
            "min-height"=>$($borrow)* $s.min_height, "max-height"=>$($borrow)* $s.max_height,
            "left"=>$($borrow)* $s.left, "right"=>$($borrow)* $s.right,"top"=>$($borrow)* $s.top,"bottom"=>$($borrow)* $s.bottom,
            "margin-left"=>$($borrow)* $s.margin_left,"margin-right"=>$($borrow)* $s.margin_right,
            "margin-top"=>$($borrow)* $s.margin_top,"margin-bottom"=>$($borrow)* $s.margin_bottom,
            "padding-left"=>$($borrow)* $s.padding_left,"padding-right"=>$($borrow)* $s.padding_right,
            "padding-top"=>$($borrow)* $s.padding_top,"padding-bottom"=>$($borrow)* $s.padding_bottom,
            _=>return $other
        };
        $body
    }};
}
impl Value {
    pub fn read(name: &str, s: &ComputedStyle) -> Option<Self> {
        Some(match name {
            "opacity" => Self::Scalar(s.opacity),
            "font-size" => Self::Scalar(s.font_size),
            "color" => Self::Color(s.color),
            "background-color" | "background" => Self::Color(s.background_color),
            "border-color" => Self::Color(s.border_top_color),
            "visibility" => Self::Hidden(s.visibility_hidden),
            "transform" | "translate" | "rotate" | "scale" => Self::Transform(s.transforms.get(name).clone()),
            _ => {
                lengths!(name, s, slot, Self::Length(slot.clone()), None,&)
            }
        })
    }
    pub fn parse(name: &str, raw: &str, s: &ComputedStyle, ctx: UnitContext) -> Option<Self> {
        let v = raw.trim();
        Some(match name {
            "opacity" => {
                let n = if let Some(value) = v.strip_suffix('%') {
                    value.parse::<f32>().ok()? / 100.
                } else {
                    v.parse().ok()?
                };
                if !n.is_finite() {
                    return None;
                }
                Self::Scalar(n)
            }
            "font-size" => Self::Scalar(parse_length(v, ctx)?.resolve(s.font_size)?),
            "color" | "background-color" | "background" | "border-color" => {
                Self::Color(parse_color(v, s.color)?)
            }
            "visibility" => Self::Hidden(matches!(v, "hidden" | "collapse")),
            "transform" | "translate" | "rotate" | "scale" => {
                Self::Transform(crate::transform::List::parse(name, v, ctx)?)
            }
            _ => Self::Length(parse_length(v, ctx)?),
        })
    }
    pub fn interpolate(self, b: Self, p: f32) -> Self {
        if p <= 0. {
            return self;
        }
        if p >= 1. {
            return b;
        }
        match (self, b) {
            (Self::Scalar(x), Self::Scalar(y)) => Self::Scalar(mix(x, y, p)),
            (Self::Color(x), Self::Color(y)) => Self::Color(color(x, y, p)),
            (Self::Length(x), Self::Length(y)) => Self::Length(length(x, y, p)),
            (Self::Transform(a), Self::Transform(b)) => Self::Transform(a.interpolate(&b, p)),
            (Self::Hidden(x), Self::Hidden(y)) => Self::Hidden(x && y),
            (x,y) => if p < 0.5 {x}else{y},
        }
    }
    pub fn apply(self, name: &str, s: &mut ComputedStyle) {
        match (name, self) {
            ("opacity", Self::Scalar(n)) => s.opacity = n.clamp(0., 1.),
            ("font-size", Self::Scalar(n)) => s.font_size = n.max(0.),
            ("color", Self::Color(c)) => s.color = c,
            ("background" | "background-color", Self::Color(c)) => s.background_color = c,
            ("border-color", Self::Color(c)) => {
                s.border_top_color = c;
                s.border_right_color = c;
                s.border_bottom_color = c;
                s.border_left_color = c;
            }
            ("visibility", Self::Hidden(v)) => s.visibility_hidden = v,
            (_, Self::Transform(list)) => s.transforms.set(name, list),
            (_, Self::Length(v)) => lengths!(name,s,slot,*slot=v,(),&mut),
            _ => {}
        }
    }
}
/// Each property has an independent set of offsets. Missing start/end
/// values refer to the underlying style at the time of sampling.
pub fn sample(
    frames: &[Frame],
    progress: f64,
    style: &ComputedStyle,
    ctx: UnitContext,
    default_easing: Option<&str>,
) -> Vec<(String, Value)> {
    let mut tracks = std::collections::BTreeMap::<&str, Vec<(f64, Value, &str)>>::new();
    for f in frames {
        for (name, raw) in &f.values {
            let resolved = style.custom_props.substitute(raw);
            if let Some(v) = Value::parse(name, &resolved, style, ctx) {
                tracks.entry(name).or_default().push((
                    f.offset,
                    v,
                    if f.easing == "linear" {
                        default_easing.unwrap_or("linear")
                    } else {
                        &f.easing
                    },
                ));
            }
        }
    }
    let mut result = Vec::with_capacity(tracks.len());
    for (name, track) in tracks {
        let Some(base) = Value::read(name, style) else {
            continue;
        };
        let index = track.partition_point(|(o, _, _)| *o <= progress);
        let (start, a, easing) = if index > 0 {
            track[index - 1].clone()
        } else {
            (0., base.clone(), "linear")
        };
        let (end, b, _) = track.get(index).cloned().unwrap_or((1., base, "linear"));
        let ratio = if end <= start {
            0.
        } else {
            (progress - start) / (end - start)
        };
        let value = a.interpolate(
            b,
            Easing::parse(easing).unwrap_or_default().at(ratio) as f32,
        );
        result.push((name.to_owned(), value));
    }
    result
}

#[derive(Clone, Debug)]
pub struct Keyframes {
    pub name: String,
    pub media: Option<String>,
    pub frames: std::sync::Arc<[Frame]>,
}
#[derive(Clone, Debug, PartialEq)]
pub struct Spec {
    pub name: String,
    pub timing: Timing,
    pub paused: bool,
}
fn time(s: &str) -> Option<f64> {
    let seconds = if let Some(v) = s.strip_suffix("ms") {
        v.parse::<f64>().ok()?
    } else {
        s.strip_suffix('s')?.parse::<f64>().ok()? * 1000.
    };
    seconds.is_finite().then_some(seconds)
}
fn shorthand(item: &str, transition: bool) -> Spec {
    let mut timing = Timing {
        easing: "ease".into(),
        fill: if transition { "backwards" } else { "none" }.into(),
        ..Default::default()
    };
    let mut name = if transition { "all" } else { "none" };
    let mut paused = false;
    let mut first = true;
    for token in crate::values::split_top_level_spaces(item) {
        if let Some(n) = time(token) {
            if first {
                timing.duration = n.max(0.);
                first = false;
            } else {
                timing.delay = n;
            }
        } else if Easing::parse(token).is_some() {
            timing.easing = token.into();
        } else if !transition && token == "infinite" {
            timing.iterations = f64::INFINITY;
        } else if !transition
            && let Ok(n) = token.parse::<f64>()
            && n >= 0.
        {
            timing.iterations = n;
        } else if !transition
            && matches!(
                token,
                "normal" | "reverse" | "alternate" | "alternate-reverse"
            )
        {
            timing.direction = token.into();
        } else if !transition && matches!(token, "forwards" | "backwards" | "both") {
            timing.fill = token.into();
        } else if !transition && matches!(token, "running" | "paused") {
            paused = token == "paused";
        } else if !matches!(token, "allow-discrete" | "initial" | "unset" | "revert") {
            name = token;
        }
    }
    Spec {
        name: name.trim_matches(['\'', '"']).into(),
        timing,
        paused,
    }
}

/// Retain only the winning shorthand and following longhands. Lists of
/// duration, delay and easing repeat to match the list of names.
#[derive(Default, Clone, Debug)]
pub struct Declarations {
    animations: List,
    transitions: List,
}
#[derive(Default, Clone, Debug)]
struct List {
    base: Vec<Spec>,
    fields: std::collections::BTreeMap<String, Vec<String>>,
}
impl List {
    fn set(&mut self, field: &str, value: &str, transition: bool) {
        let items = split_top_level_commas(value).into_iter().take(64);
        if field.is_empty() {
            self.base = items.map(|v| shorthand(v.trim(), transition)).collect();
            self.fields.clear();
        } else {
            self.fields
                .insert(field.into(), items.map(|s| s.trim().to_owned()).collect());
        }
    }
    fn items(&self, transition: bool) -> Vec<Spec> {
        if self.fields.is_empty() {
            return self.base.clone();
        }
        let count = self
            .fields
            .get(if transition { "-property" } else { "-name" })
            .map_or(self.base.len().max(1), Vec::len);
        let mut out = Vec::new();
        for i in 0..count {
            let mut spec = if self.base.is_empty() {
                shorthand("", transition)
            } else {
                self.base[i % self.base.len()].clone()
            };
            for (key, items) in &self.fields {
                if items.is_empty() {
                    continue;
                }
                let value = &items[i % items.len()];
                let t = &mut spec.timing;
                match key.as_str() {
                    "-property" | "-name" => {
                        spec.name = value.trim_matches(['\'', '"']).to_string()
                    }
                    "-duration" => t.duration = time(value).unwrap_or(0.).max(0.),
                    "-delay" => t.delay = time(value).unwrap_or(0.),
                    "-iteration-count" => {
                        t.iterations = if value == "infinite" {
                            f64::INFINITY
                        } else {
                            value.parse::<f64>().unwrap_or(1.).max(0.)
                        }
                    }
                    "-play-state" => spec.paused = value == "paused",
                    "-fill-mode" => t.fill = value.clone(),
                    "-direction" => t.direction = value.clone(),
                    "-timing-function" if Easing::parse(value).is_some() => {
                        t.easing = value.clone()
                    }
                    _ => {}
                }
            }
            out.push(spec);
        }
        out
    }
}
impl Declarations {
    pub(crate) fn set(&mut self, key: &str, value: &str) {
        let key = key.strip_prefix("-webkit-").unwrap_or(key);
        if let Some(field) = key.strip_prefix("animation") {
            self.animations.set(field, value, false);
        } else if let Some(field) = key.strip_prefix("transition") {
            self.transitions.set(field, value, true);
        }
    }
    pub fn animations(&self) -> Vec<Spec> {
        self.animations.items(false)
    }
    pub fn transitions(&self) -> Vec<Spec> {
        self.transitions.items(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn css_track_lists_repeat_and_resolve_subranges() {
        let mut spec = Declarations::default();
        spec.set(
            "animation",
            "slide 1s ease 2 alternate both, fade 120ms steps(4, end) -60ms paused",
        );
        spec.set("animation-duration", "200ms");
        let tracks = spec.animations();
        assert_eq!(tracks.len(), 2);
        assert_eq!(tracks[0].name, "slide");
        assert_eq!(tracks[0].timing.sample(400.), Some((0., 1.)));
        assert!(tracks[1].paused);
        assert_eq!(tracks[1].timing.sample(0.), Some((0.25, 0.)));
        spec.set("transition", "opacity .25s ease-out, transform 1s 15ms");
        assert_eq!(spec.transitions()[0].timing.duration, 250.);
        assert_eq!(spec.transitions()[1].timing.delay, 15.);
    }
}
