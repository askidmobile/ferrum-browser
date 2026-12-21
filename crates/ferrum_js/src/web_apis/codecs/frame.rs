//! NV12 frames with explicit plane layouts. Do not expose decoder pitch,
//! uninitialized padding, or stale data from a previous surface.
use super::*;
use ferrum_media::{Format, Sample};

#[derive(Clone)]
pub(super) struct Frame {
    pixels: Option<Arc<Bytes>>,
    width: u32,
    height: u32,
    display: (u32, u32),
    stamp: Stamp,
    space: Option<(bool, bool)>,
}

#[derive(Clone, Copy)]
struct Plane {
    offset: usize,
    stride: usize,
    width: usize,
    rows: usize,
}
impl Plane {
    fn end(&self) -> usize {
        self.offset + self.rows * self.stride
    }
    fn pos(&self, row: usize) -> usize {
        self.offset + row * self.stride
    }
    fn js(&self, rt: &mut JsRuntime) -> JsVal {
        let id = rt.alloc_plain_obj();
        rt.set_prop_raw(id, "offset", JsVal::Number(self.offset as f64));
        rt.set_prop_raw(id, "stride", JsVal::Number(self.stride as f64));
        JsVal::Object(id)
    }
}
type Layout = [Plane; 2];
fn tight(width: u32, height: u32) -> Layout {
    let (w, h) = (width as usize, height as usize);
    let uv = w.next_multiple_of(2);
    [
        Plane {
            offset: 0,
            stride: w,
            width: w,
            rows: h,
        },
        Plane {
            offset: w * h,
            stride: uv,
            width: uv,
            rows: h.div_ceil(2),
        },
    ]
}
fn length(layout: Layout) -> usize {
    layout[0].end().max(layout[1].end())
}
fn layout(rt: &mut JsRuntime, init: &JsVal, mut planes: Layout) -> Result<Layout, JsVal> {
    if matches!(init, JsVal::Undefined | JsVal::Null) {
        return Ok(planes);
    }
    object(rt, init)?;
    let value = rt.get_prop(init, "layout")?;
    if matches!(value, JsVal::Undefined) {
        return Ok(planes);
    }
    let mut n = 0;
    rt.collect_iterated_with(&value, |rt, item| {
        let Some(p) = planes.get_mut(n) else {
            return Err(invalid(rt));
        };
        let offset = rt.get_prop(&item, "offset")?;
        let stride = rt.get_prop(&item, "stride")?;
        p.offset = integer(rt, &offset, 0., u32::MAX as f64)? as usize;
        p.stride = integer(rt, &stride, p.width as f64, u32::MAX as f64)? as usize;
        // The WebCodecs plane allocation is stride * rows, including
        // the final padding. Bounds here keep all later indexing in range.
        if p.stride
            .checked_mul(p.rows)
            .and_then(|len| len.checked_add(p.offset))
            .is_none_or(|n| n > u32::MAX as usize)
        {
            return Err(invalid(rt));
        }
        n += 1;
        Ok(())
    })?;
    if n != 2 || (planes[0].end() > planes[1].offset && planes[1].end() > planes[0].offset) {
        return Err(invalid(rt));
    }
    Ok(planes)
}

impl Frame {
    pub(super) fn decoded(
        sample: Sample,
        stamp: Stamp,
        budget: &Arc<AtomicUsize>,
        display: Option<(u32, u32)>,
    ) -> Option<Self> {
        let Format::Nv12 {
            width,
            height,
            pitch,
            rows,
            bt709,
            full,
        } = sample.format
        else {
            return None;
        };
        if width == 0
            || height == 0
            || width > 4096
            || height > 4096
            || rows < height
            || pitch < width.next_multiple_of(2)
        {
            return None;
        }
        let packed = tight(width, height);
        let mut bytes = vec![0; length(packed)];
        for plane in packed {
            let source = if plane.offset == 0 {
                0
            } else {
                (pitch as usize).checked_mul(rows as usize)?
            };
            for row in 0..plane.rows {
                let pos = source.checked_add(row.checked_mul(pitch as usize)?)?;
                let dst = plane.pos(row);
                bytes[dst..dst + plane.width]
                    .copy_from_slice(sample.data.get(pos..pos.checked_add(plane.width)?)?);
            }
        }
        Some(Self {
            pixels: Some(Bytes::new(bytes, budget)?),
            width,
            height,
            stamp,
            display: display.unwrap_or((width, height)),
            space: Some((bt709, full)),
        })
    }
    fn options(&self, rt: &mut JsRuntime, opt: &JsVal) -> Result<Layout, JsVal> {
        if self.pixels.is_none() {
            return Err(state_error(rt));
        }
        if !matches!(opt, JsVal::Null | JsVal::Undefined) {
            let format = rt.get_prop(opt, "format")?;
            if !matches!(format, JsVal::Undefined) && &*rt.checked_text(&format)? != "NV12" {
                return Err(unsupported(rt));
            }
            for k in ["rect", "colorSpace"] {
                if !matches!(rt.get_prop(opt, k)?, JsVal::Undefined) {
                    return Err(unsupported(rt));
                }
            }
        }
        layout(rt, opt, tight(self.width, self.height))
    }
}

pub(super) fn wrap(rt: &mut JsRuntime, f: Frame) -> JsVal {
    let id = rt.alloc_obj(Some(rt.dom_interfaces["VideoFrame"]), ObjectKind::Ordinary);
    rt.video_codecs.frames.insert(id, f);
    JsVal::Object(id)
}
fn frame(rt: &mut JsRuntime, t: &JsVal) -> Result<Frame, JsVal> {
    let id = object(rt, t)?;
    rt.video_codecs
        .frames
        .get(&id)
        .cloned()
        .ok_or_else(|| invalid(rt))
}
fn create(rt: &mut JsRuntime, _: JsVal, a: &[JsVal]) -> ResultVal {
    let src = first(a);
    let id = object(rt, src)?;
    let init = a.get(1).unwrap_or(&JsVal::Undefined);
    if rt.video_codecs.frames.contains_key(&id) && matches!(init, JsVal::Undefined | JsVal::Null) {
        return clone_frame(rt, src.clone(), &[]);
    }
    object(rt, init)?;
    for option in ["visibleRect", "colorSpace", "rotation", "flip"] {
        if !matches!(rt.get_prop(init, option)?, JsVal::Undefined) {
            return Err(unsupported(rt));
        }
    }
    let fmt = rt.get_prop(init, "format")?;
    if matches!(fmt, JsVal::Undefined) {
        return Err(invalid(rt));
    }
    if &*rt.checked_text(&fmt)? != "NV12" {
        return Err(unsupported(rt));
    }
    let (width, height) =
        size(rt, init, "codedWidth", "codedHeight")?.ok_or_else(|| invalid(rt))?;
    let display = size(rt, init, "displayWidth", "displayHeight")?.unwrap_or((width, height));
    if width > 4096 || height > 4096 || width * height > 4096 * 2304 {
        return Err(unsupported(rt));
    }
    let stamp = stamp(rt, init)?;
    let packed = tight(width, height);
    let planes = layout(rt, init, packed)?;
    let discard = transfers(rt, init)?;
    let (b, at, len) = view(rt, src)?;
    if len < length(planes) {
        return Err(invalid(rt));
    }
    let mut data = vec![0; length(packed)];
    for (from, to) in planes.into_iter().zip(packed) {
        for row in 0..from.rows {
            let dst = to.pos(row);
            b.read(at + from.pos(row), &mut data[dst..dst + from.width]);
        }
    }
    let pixels = Some(Bytes::new(data, &rt.video_codecs.budget).ok_or_else(|| quota(rt))?);
    for id in discard {
        rt.take_buffer(id);
    }
    Ok(wrap(
        rt,
        Frame {
            pixels,
            width,
            height,
            display,
            stamp,
            space: None,
        },
    ))
}
fn clone_frame(rt: &mut JsRuntime, t: JsVal, _: &[JsVal]) -> ResultVal {
    let f = frame(rt, &t)?;
    if f.pixels.is_none() {
        return Err(state_error(rt));
    }
    Ok(wrap(rt, f))
}
fn copy(rt: &mut JsRuntime, t: JsVal, args: &[JsVal]) -> ResultVal {
    let f = frame(rt, &t)?;
    let planes = f.options(rt, args.get(1).unwrap_or(&JsVal::Undefined))?;
    let (b, at) = destination(rt, first(args), length(planes))?;
    let src = f.pixels.ok_or_else(|| state_error(rt))?;
    for (from, to) in tight(f.width, f.height).into_iter().zip(planes) {
        for row in 0..from.rows {
            let pos = from.pos(row);
            b.write(at + to.pos(row), &src.data[pos..pos + from.width]);
        }
    }
    let values = planes.map(|p| p.js(rt));
    Ok(JsVal::Object(rt.alloc_array(values.into())))
}
fn rect(rt: &mut JsRuntime, t: JsVal, _: &[JsVal]) -> ResultVal {
    let f = frame(rt, &t)?;
    if f.pixels.is_none() {
        return Ok(JsVal::Null);
    }
    Ok(crate::geometry::readonly_rect(
        rt,
        [0., 0., f.width as f64, f.height as f64],
    ))
}
pub(super) fn install(rt: &mut JsRuntime) {
    let (_, p) = channels::interface(rt, "VideoFrame", create, false);
    getter(rt, p, "format", "get format", |rt, t, _| {
        Ok(if frame(rt, &t)?.pixels.is_some() {
            JsVal::str("NV12")
        } else {
            JsVal::Null
        })
    });
    getter(rt, p, "codedWidth", "get codedWidth", |rt, t, _| {
        Ok(JsVal::Number(frame(rt, &t)?.width as f64))
    });
    getter(rt, p, "codedHeight", "get codedHeight", |rt, t, _| {
        Ok(JsVal::Number(frame(rt, &t)?.height as f64))
    });
    getter(rt, p, "displayWidth", "get displayWidth", |rt, t, _| {
        Ok(JsVal::Number(frame(rt, &t)?.display.0 as f64))
    });
    getter(rt, p, "displayHeight", "get displayHeight", |rt, t, _| {
        Ok(JsVal::Number(frame(rt, &t)?.display.1 as f64))
    });
    getter(rt, p, "timestamp", "get timestamp", |rt, t, _| {
        Ok(JsVal::Number(frame(rt, &t)?.stamp.timestamp as f64))
    });
    getter(rt, p, "duration", "get duration", |rt, t, _| {
        Ok(frame(rt, &t)?.stamp.duration())
    });
    getter(rt, p, "rotation", "get rotation", |rt, t, _| {
        frame(rt, &t)?;
        Ok(JsVal::Number(0.))
    });
    getter(rt, p, "flip", "get flip", |rt, t, _| {
        frame(rt, &t)?;
        Ok(JsVal::Bool(false))
    });
    getter(rt, p, "visibleRect", "get visibleRect", rect);
    getter(rt, p, "codedRect", "get codedRect", rect);
    getter(rt, p, "colorSpace", "get colorSpace", |rt, t, _| {
        let f = frame(rt, &t)?;
        let o = rt.alloc_plain_obj();
        rt.set_prop_raw(
            o,
            "fullRange",
            f.space.map_or(JsVal::Null, |(_, full)| JsVal::Bool(full)),
        );
        rt.set_prop_raw(
            o,
            "matrix",
            f.space.map_or(JsVal::Null, |(hd, _)| {
                JsVal::str(if hd { "bt709" } else { "smpte170m" })
            }),
        );
        rt.set_prop_raw(o, "primaries", JsVal::Null);
        rt.set_prop_raw(o, "transfer", JsVal::Null);
        Ok(JsVal::Object(o))
    });
    rt.set_native_method(p, "copyTo", |rt, t, a| {
        let r = copy(rt, t, a);
        promise(rt, r)
    });
    rt.set_native_method(p, "allocationSize", |rt, t, a| {
        let f = frame(rt, &t)?;
        Ok(JsVal::Number(length(f.options(rt, first(a))?) as f64))
    });
    rt.set_native_method(p, "clone", clone_frame);
    rt.set_native_method(p, "close", |rt, t, _| {
        let id = object(rt, &t)?;
        let Some(f) = rt.video_codecs.frames.get_mut(&id) else {
            return Err(invalid(rt));
        };
        f.pixels = None;
        f.width = 0;
        f.height = 0;
        f.display = (0, 0);
        f.space = None;
        Ok(JsVal::Undefined)
    });
    idl::finish(rt, "VideoFrame", None, 1, "copyTo", "");
}
