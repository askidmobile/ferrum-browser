//! ECMA-402 Segmenter. Independent iterators share one immutable break map.
//! Unicode rules are also used by the native text editors. JS indices count
//! UTF-16 code units, including lone surrogates, instead of UTF-8 bytes.
use super::*;
use crate::value::JsString;
use ferrum_net::unicode::breaks::{Granularity, boundaries, word_like};

const SEGMENTS: &str = "%SegmentsPrototype%";
const ITERATOR: &str = "%IntlSegmentIteratorPrototype%";

pub(super) struct Text {
    input: JsString,
    units: Vec<u16>,
    edges: Vec<u32>,
    word: bool,
}
impl Text {
    fn new(input: JsString, granularity: Granularity) -> Self {
        // A replacement character in the scalar view of an unpaired
        // surrogate has the same UTF-16 width as the original code unit.
        let mut edges = boundaries(input.chars(), granularity);
        if edges.last().copied() != Some(input.utf16_len() as u32) {
            let mut chars = input.chars();
            let (mut index, mut units) = (0, 0);
            for edge in &mut edges {
                units += chars
                    .by_ref()
                    .take((*edge - index) as usize)
                    .map(char::len_utf16)
                    .sum::<usize>();
                index = *edge;
                *edge = units as u32;
            }
        }
        Self {
            units: input.units().collect(),
            input,
            edges,
            word: granularity == Granularity::Word,
        }
    }
    fn data(&self, rt: &mut JsRuntime, n: usize) -> JsVal {
        let start = self.edges[n] as usize;
        let end = self.edges[n + 1] as usize;
        let value = JsString::from_units(&self.units[start..end]);
        let word = self.word && value.chars().any(word_like);
        let d = rt.alloc_plain_obj();
        rt.set_prop_raw(d, "segment", JsVal::Str(value));
        rt.set_prop_raw(d, "index", JsVal::Number(start as f64));
        rt.set_prop_raw(d, "input", JsVal::Str(self.input.clone()));
        if self.word {
            rt.set_prop_raw(d, "isWordLike", JsVal::Bool(word))
        }
        JsVal::Object(d)
    }
}

pub(super) fn install(rt: &mut JsRuntime, intl: ObjId) {
    let proto = constructor(rt, intl, "Segmenter", |rt, _, args| {
        let (settings, opts) = Settings::read(rt, args, false)?;
        opts.require_object(rt)?;
        let granularity =
            opts.enumerated(rt, "granularity", "grapheme word sentence", "grapheme")?;
        object(rt, "Segmenter", Service::Segmenter(settings, granularity))
    });
    method(rt, proto, "resolvedOptions", 0, |rt, t, _| {
        let i = instance(rt, &t)?;
        let Service::Segmenter(settings, granularity) = &i.service else {
            return Err(incompatible(rt));
        };
        let out = settings.resolved(rt, false);
        rt.set_prop_raw(out, "granularity", JsVal::str(*granularity));
        Ok(JsVal::Object(out))
    });
    method(rt, proto, "segment", 1, |rt, t, args| {
        let i = instance(rt, &t)?;
        let Service::Segmenter(_, granularity) = &i.service else {
            return Err(incompatible(rt));
        };
        let mode = match *granularity {
            "word" => Granularity::Word,
            "sentence" => Granularity::Sentence,
            _ => Granularity::Grapheme,
        };
        let input = rt.checked_text(args.first().unwrap_or(&JsVal::Undefined))?;
        if input.utf16_len() > 4 * 1024 * 1024 {
            return Err(rt.throw_str("RangeError: segment input too large"));
        }
        object(
            rt,
            SEGMENTS,
            Service::Segments(Rc::new(Text::new(input, mode))),
        )
    });

    let segments = rt.alloc_plain_obj();
    rt.dom_interfaces.insert(SEGMENTS, segments);
    method(rt, segments, "containing", 1, |rt, t, args| {
        let i = instance(rt, &t)?;
        let Service::Segments(text) = &i.service else {
            return Err(incompatible(rt));
        };
        let index = rt
            .number_checked(args.first().unwrap_or(&JsVal::Undefined))?
            .trunc();
        if index < 0.0 || index as usize >= text.units.len() {
            return Ok(JsVal::Undefined);
        }
        let n = text.edges.partition_point(|&offset| offset <= index as u32) - 1;
        Ok(text.data(rt, n))
    });
    let iter = rt.alloc_native_fn("[Symbol.iterator]", |rt, t, _| {
        let i = instance(rt, &t)?;
        let Service::Segments(text) = &i.service else {
            return Err(incompatible(rt));
        };
        object(
            rt,
            ITERATOR,
            Service::SegmentIterator(text.clone(), Cell::new(0)),
        )
    });
    rt.set_hidden(segments, "@@iterator", JsVal::Object(iter));

    let iterator = rt.alloc_obj(Some(rt.iterator_prototype()), ObjectKind::Ordinary);
    rt.dom_interfaces.insert(ITERATOR, iterator);
    rt.set_hidden(
        iterator,
        "@@toStringTag",
        JsVal::str("Segmenter String Iterator"),
    );
    rt.heap[iterator.0]
        .props
        .get_mut("@@toStringTag")
        .unwrap()
        .writable = false;
    method(rt, iterator, "next", 0, |rt, t, _| {
        let i = instance(rt, &t)?;
        let Service::SegmentIterator(text, pos) = &i.service else {
            return Err(incompatible(rt));
        };
        let n = pos.get();
        let done = n + 1 >= text.edges.len();
        let value = if done {
            JsVal::Undefined
        } else {
            pos.set(n + 1);
            text.data(rt, n)
        };
        let result = rt.alloc_plain_obj();
        rt.set_prop_raw(result, "value", value);
        rt.set_prop_raw(result, "done", JsVal::Bool(done));
        Ok(JsVal::Object(result))
    });
}
