//! DurationFormat uses the same exact decimal, plural, unit and list
//! patterns as NumberFormat and ListFormat. No host Intl objects or calls
//! to mutable JavaScript prototypes are needed.
use super::*;
use crate::temporal::{DURATION_NAMES as NAMES, duration_fields};

#[derive(Clone, Copy, Default)]
struct Unit {
    style: &'static str,
    always: bool,
}
impl Unit {
    fn numeric(self) -> bool {
        matches!(self.style, "numeric" | "2-digit")
    }
}
pub(super) struct Format {
    settings: Settings,
    style: &'static str,
    units: [Unit; 10],
    digits: Option<usize>,
    separators: [&'static str; 2],
}
struct Piece {
    unit: Option<&'static str>,
    parts: Parts,
}
impl Piece {
    fn literal(text: &str) -> Self {
        let mut parts = Parts::default();
        parts.put("literal", text);
        Self { unit: None, parts }
    }
}
impl Format {
    fn create(rt: &mut JsRuntime, args: &[JsVal]) -> Result<Self, JsVal> {
        let (settings, opts) = Settings::read(rt, args, true)?;
        opts.require_object(rt)?;
        let style = opts.enumerated(rt, "style", "long short narrow digital", "short")?;
        let pattern = settings.locale.lookup("duration/hms").unwrap_or("h:mm:ss");
        let sep = settings.symbols("timeSeparator", ":");
        let between = |a: char, b: char| {
            pattern
                .rsplit_once(a)
                .and_then(|(_, s)| s.split_once(b))
                .map(|(s, _)| if s == ":" { sep } else { s })
                .unwrap_or(sep)
        };
        let separators = [between('h', 'm'), between('m', 's')];
        let mut units = [Unit::default(); 10];
        let mut previous = false;
        for (i, name) in NAMES.iter().enumerate() {
            let styles = match i {
                0..=3 => "long short narrow",
                4..=6 => "long short narrow numeric 2-digit",
                _ => "long short narrow numeric",
            };
            let option = opts.choice(rt, name, styles)?;
            let digital = style == "digital";
            let mut value = option.unwrap_or(if digital && i < 4 {
                "short"
            } else if digital || previous {
                "numeric"
            } else {
                style
            });
            let numeric = matches!(value, "numeric" | "2-digit");
            let fractional = i >= 7 && numeric;
            let default = if !fractional
                && (option.is_some() || (4..=6).contains(&i) && (digital || previous))
            {
                "always"
            } else {
                "auto"
            };
            let display = opts.enumerated(rt, &format!("{name}Display"), "auto always", default)?;
            if previous && !numeric || fractional && display == "always" {
                return Err(rt.throw_str(format!("RangeError: incompatible {name} style")));
            }
            if i == 4 && numeric && pattern.contains("hh") || (5..=6).contains(&i) && previous {
                value = "2-digit"
            }
            units[i] = Unit {
                style: value,
                always: display == "always",
            };
            previous = numeric;
        }
        let digits = opts.integer(rt, "fractionalDigits", 0, 9)?;
        Ok(Self {
            settings,
            style,
            units,
            digits,
            separators,
        })
    }
    fn resolved(&self, rt: &mut JsRuntime) -> Value {
        let obj = self.settings.resolved(rt, true);
        rt.set_prop_raw(obj, "style", JsVal::str(self.style));
        for (name, unit) in NAMES.iter().zip(self.units) {
            rt.set_prop_raw(obj, name, JsVal::str(unit.style));
            rt.set_prop_raw(
                obj,
                &format!("{name}Display"),
                JsVal::str(if unit.always { "always" } else { "auto" }),
            );
        }
        if let Some(digits) = self.digits {
            rt.set_prop_raw(obj, "fractionalDigits", JsVal::Number(digits as f64))
        }
        Ok(JsVal::Object(obj))
    }
    fn number(
        &self,
        fields: &[i128; 10],
        i: usize,
        negative: &mut bool,
        fractional: bool,
    ) -> Piece {
        let unit = NAMES[i].trim_end_matches('s');
        let text = if fractional {
            // Work in billionths of the displayed unit. Large
            // subsecond fields can carry into the integer part.
            let scaled = fields[i..]
                .iter()
                .enumerate()
                .map(|(n, v)| v.abs() * 10i128.pow(9 - n as u32 * 3))
                .sum::<i128>();
            format!("{}.{:09}", scaled / 1_000_000_000, scaled % 1_000_000_000)
        } else {
            fields[i].abs().to_string()
        };
        let precision = fractional.then(|| self.digits.map_or((0, 9), |n| (n, n)));
        let parts = numbers::Format::duration(
            self.settings.clone(),
            unit,
            self.units[i].style,
            precision,
            *negative,
            &text,
        );
        *negative = false;
        Piece {
            unit: Some(unit),
            parts,
        }
    }
    fn clock(&self, fields: &[i128; 10], start: usize, negative: &mut bool) -> Vec<Piece> {
        let hours = start == 4 && (self.units[4].always || fields[4] != 0);
        let seconds = self.units[6].always || fields[6..].iter().any(|n| *n != 0);
        let minutes = start <= 5 && (hours && seconds || fields[5] != 0 || self.units[5].always);
        let mut group = Vec::new();
        for (i, show) in (4..=6).zip([hours, minutes, seconds]) {
            if !show {
                continue;
            }
            if !group.is_empty() {
                group.push(Piece::literal(self.separators[i - 5]))
            }
            group.push(self.number(fields, i, negative, i == 6))
        }
        group
    }
    fn render(&self, rt: &mut JsRuntime, fields: [i128; 10], parts: bool) -> Value {
        let mut negative = fields.iter().any(|v| *v < 0);
        let mut groups = Vec::new();
        for (i, unit) in self.units.iter().enumerate() {
            if unit.numeric() {
                let group = self.clock(&fields, i, &mut negative);
                if !group.is_empty() {
                    groups.push(group)
                }
                break;
            }
            let fractional = (6..9).contains(&i) && self.units[i + 1].numeric();
            let present = fields[i] != 0 || fractional && fields[i + 1..].iter().any(|n| *n != 0);
            if unit.always || present {
                groups.push(vec![self.number(&fields, i, &mut negative, fractional)]);
            }
            if fractional {
                break;
            }
        }
        let list = sequences::List::units(self.settings.clone(), self.style);
        let count = groups.len();
        let mut pieces = Vec::new();
        for (i, group) in groups.into_iter().enumerate() {
            if i > 0 {
                pieces.push(Piece::literal(list.separator(i, count)))
            }
            pieces.extend(group)
        }
        if parts {
            let mut out = Vec::new();
            for piece in pieces {
                out.extend(piece.parts.labelled(rt, piece.unit, None, true));
            }
            Ok(JsVal::Object(rt.alloc_array(out)))
        } else {
            Ok(JsVal::str(
                pieces
                    .iter()
                    .map(|piece| piece.parts.text())
                    .collect::<String>(),
            ))
        }
    }
}
fn format(rt: &mut JsRuntime, t: JsVal, args: &[JsVal], parts: bool) -> Value {
    let inst = instance(rt, &t)?;
    let Service::Duration(f) = &inst.service else {
        return Err(incompatible(rt));
    };
    let fields = duration_fields(rt, args.first().unwrap_or(&JsVal::Undefined))?;
    f.render(rt, fields, parts)
}
pub(crate) fn localized(rt: &mut JsRuntime, fields: [i128; 10], args: &[JsVal]) -> Value {
    Format::create(rt, args)?.render(rt, fields, false)
}
pub(super) fn install(rt: &mut JsRuntime, intl: ObjId) {
    let p = constructor(rt, intl, "DurationFormat", |rt, _, args| {
        let f = Format::create(rt, args)?;
        object(rt, "DurationFormat", Service::Duration(f))
    });
    method(rt, p, "format", 1, |rt, t, args| format(rt, t, args, false));
    method(rt, p, "formatToParts", 1, |rt, t, args| {
        format(rt, t, args, true)
    });
    method(rt, p, "resolvedOptions", 0, |rt, t, _| {
        let inst = instance(rt, &t)?;
        let Service::Duration(f) = &inst.service else {
            return Err(incompatible(rt));
        };
        f.resolved(rt)
    });
}
