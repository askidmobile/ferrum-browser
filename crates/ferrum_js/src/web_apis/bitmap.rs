//! Canvas bitmap lifecycle. Origin cleanliness lives with the decoded
//! source and drawing buffer, never with an author-writable JS property.
use super::*;
use ferrum_html::Document;
use ferrum_image::ImageResource;
use std::collections::HashMap;

type ResultVal = Result<JsVal, JsVal>;
pub(crate) const MAX_PIXELS: u64 = 4096 * 4096;
const MAX_BACKING: usize = 256 * 1024 * 1024;

/// JavaScript reads and writes the live context. The renderer consumes an
/// independent DOM snapshot only after the outer script, tick or event.
#[derive(Default)]
pub(crate) struct CanvasUpdates {
    active: bool,
    pending: std::collections::HashSet<NodeId, crate::value::fxhash::FxBuildHasher>,
}

struct CanvasBatch<'a>(&'a mut JsRuntime);

impl Drop for CanvasBatch<'_> {
    fn drop(&mut self) {
        let rt = &mut *self.0;
        rt.canvas_updates.active = false;
        if !rt.canvas_updates.pending.is_empty() {
            let mut pending = std::mem::take(&mut rt.canvas_updates.pending);
            for node in pending.drain() {
                rt.publish_canvas(node);
            }
            rt.canvas_updates.pending = pending;
        }
    }
}

fn fits(rt: &JsRuntime, node: NodeId, size: (u32, u32), gl: bool) -> bool {
    // Include the separate immutable compositing snapshot and WebGL depth.
    let mut total = size.0 as usize * size.1 as usize * if gl { 12 } else { 8 };
    for (id, c) in &rt.canvas2d_map {
        if *id != node {
            total = total.saturating_add(c.surface.data.len() * 2)
        }
    }
    for (id, c) in &rt.webgl_map {
        if *id != node {
            total = total.saturating_add(c.color_buffer.len() * 3)
        }
    }
    total <= MAX_BACKING
}
impl JsRuntime {
    pub(crate) fn with_canvas_batch<T>(&mut self, run: impl FnOnce(&mut Self) -> T) -> T {
        if self.canvas_updates.active {
            return run(self);
        }
        self.canvas_updates.active = true;
        let batch = CanvasBatch(self);
        run(&mut *batch.0)
    }

    pub(super) fn canvas_changed(&mut self, node: NodeId) {
        // Evaluate connection at draw time, even if the script subsequently
        // moves or removes the canvas before this batch is published.
        let in_child_realm = self.realms.is_connected_node(&self.doc, node);
        self.canvas_dirty =
            self.canvas_dirty || is_connected_to_main_doc(&self.doc, node) || in_child_realm;
        if self.canvas_updates.active {
            self.canvas_updates.pending.insert(node);
        } else {
            // Standalone host calls have no enclosing script/tick to flush.
            self.publish_canvas(node);
        }
    }

    fn publish_canvas(&mut self, node: NodeId) {
        if self.doc.canvas_resets.contains(&node) {
            return;
        }
        let (w, h, pixels) = if let Some(c) = self.canvas2d_map.get(&node) {
            (c.surface.width, c.surface.height, &c.surface.data)
        } else if let Some(gl) = self.webgl_map.get(&node) {
            (gl.width, gl.height, &gl.color_buffer)
        } else {
            return;
        };
        let surface = self.doc.canvas_surfaces.entry(node)
            .or_insert_with(|| CanvasSurface::new(w, h));
        if (surface.width, surface.height) == (w, h) {
            surface.rgba.clone_from(pixels);
        }
        self.doc.bump_canvas_version(node);
        if self.realms.is_connected_node(&self.doc, node) {
            self.doc.mark_dirty();
        }
    }

    fn flush_canvas_source(&mut self, node: NodeId) {
        if self.canvas_updates.pending.remove(&node) {
            self.publish_canvas(node);
        }
    }

    pub(crate) fn reset_canvas_buffers(&mut self) {
        if self.doc.canvas_resets.is_empty() {
            return;
        }
        for node in std::mem::take(&mut self.doc.canvas_resets) {
            // Even setting width to its current value clears the bitmap.
            self.canvas_updates.pending.remove(&node);
            let Some(&(_, kind)) = self.canvas_contexts.get(&node) else {
                continue;
            };
            let mut size = canvas_dimensions(self, node);
            if !fits(self, node, size, kind != "2d") {
                size = (0, 0)
            }
            if let Some(c) = self.canvas2d_map.get_mut(&node) {
                c.resize(size.0, size.1)
            }
            if let Some(c) = self.webgl_map.get_mut(&node) {
                c.resize(size.0, size.1)
            }
        }
    }
}

fn readonly(rt: &mut JsRuntime, obj: ObjId, name: &str, value: JsVal) {
    let mut slot = PropSlot::data(value);
    slot.writable = false;
    slot.configurable = false;
    rt.heap[obj.0].put(name, slot);
}

pub(super) fn install(rt: &mut JsRuntime) {
    let proto = rt.dom_interfaces["HTMLCanvasElement"];
    rt.set_native_method(proto, "getContext", context);
    rt.set_native_method(proto, "toDataURL", |rt, this, _| {
        let Some(png) = snapshot(rt, &this)? else {
            return Ok(JsVal::str("data:,"));
        };
        Ok(JsVal::str(format!(
            "data:image/png;base64,{}",
            base64::encode(&png)
        )))
    });
    rt.set_native_method(proto, "toBlob", |rt, this, a| {
        let cb = a.first().cloned().unwrap_or(JsVal::Undefined);
        let value = match snapshot(rt, &this)? {
            None => JsVal::Null,
            Some(png) => crate::blob::Blob::new(png, "image/png").into_value(rt),
        };
        rt.queue_callback(cb, value)?;
        Ok(JsVal::Undefined)
    });
    let cp = rt.canvas2d_proto;
    let image_data = rt.alloc_plain_obj();
    let webgl2 = rt.alloc_obj(Some(rt.webgl_proto), ObjectKind::Ordinary);
    for (name, p) in [
        ("ImageData", image_data),
        ("CanvasRenderingContext2D", cp),
        ("WebGLRenderingContext", rt.webgl_proto),
        ("WebGL2RenderingContext", webgl2),
    ] {
        let ctor = if name == "ImageData" {
            rt.alloc_native_fn(name, construct_image_data)
        } else {
            rt.alloc_native_fn(name, |rt, _, _| {
                Err(rt.throw_str("TypeError: Illegal constructor"))
            })
        };
        rt.dom_interfaces.insert(name, p);
        rt.set_hidden(p, "@@toStringTag", JsVal::str(name));
        rt.set_prop_raw(ctor, "prototype", JsVal::Object(p));
        rt.set_hidden(p, "constructor", JsVal::Object(ctor));
        rt.set_global(name, JsVal::Object(ctor));
    }
    rt.set_native_method(cp, "drawImage", draw_image);
    rt.set_native_method(cp, "createImageData", create_image_data);
    rt.set_native_method(cp, "getImageData", get_image_data);
    rt.set_native_method(cp, "putImageData", put_image_data);
    rt.set_native_method(cp, "reset", |rt, this, _| {
        let node = canvas_id(rt, &this)?;
        rt.doc.canvas_resets.insert(node);
        rt.doc.canvas_tainted.remove(&node);
        if let Some(s) = rt.doc.canvas_surfaces.get_mut(&node) {
            s.rgba = Vec::new();
        }
        rt.doc.bump_canvas_version(node);
        let in_child_realm = rt.realms.is_connected_node(&rt.doc, node);
        rt.canvas_dirty =
            rt.canvas_dirty || is_connected_to_main_doc(&rt.doc, node) || in_child_realm;
        if in_child_realm {
            rt.doc.mark_dirty();
        }
        rt.reset_canvas_buffers();
        Ok(JsVal::Undefined)
    });
}

fn canvas_element(rt: &mut JsRuntime, this: &JsVal) -> Result<NodeId, JsVal> {
    unwrap_dom_node(rt, this)
        .filter(|id| rt.doc.canvas_surfaces.contains_key(id))
        .ok_or_else(|| rt.throw_str("TypeError: Expected a canvas"))
}

pub(super) fn canvas_id(rt: &mut JsRuntime, this: &JsVal) -> Result<NodeId, JsVal> {
    rt.reset_canvas_buffers();
    unwrap_c2d(rt, this).ok_or_else(|| rt.throw_str("TypeError: Expected a 2D context"))
}

fn context(rt: &mut JsRuntime, this: JsVal, a: &[JsVal]) -> ResultVal {
    let node = canvas_element(rt, &this)?;
    let Some(requested) = a.first() else {
        return Err(rt.throw_str("TypeError: Expected a context id"));
    };
    let kind = match rt.val_to_string(requested).as_str() {
        "2d" => "2d",
        "webgl" | "experimental-webgl" => "webgl",
        "webgl2" => "webgl2",
        _ => return Ok(JsVal::Null),
    };
    rt.reset_canvas_buffers();
    if let Some(&(id, old)) = rt.canvas_contexts.get(&node) {
        return Ok(if old == kind {
            JsVal::Object(id)
        } else {
            JsVal::Null
        });
    }
    let (w, h) = canvas_dimensions(rt, node);
    if rt.canvas_contexts.len() >= 2048 || !fits(rt, node, (w, h), kind != "2d") {
        return Ok(JsVal::Null);
    }
    let obj = if kind == "2d" {
        rt.canvas2d_map.insert(node, Canvas2dContext::new(w, h));
        rt.alloc_obj(Some(rt.canvas2d_proto), ObjectKind::Canvas2D(node))
    } else {
        rt.webgl_map.insert(node, WebGlContext::new(w, h));
        let p = if kind == "webgl2" {
            rt.dom_interfaces["WebGL2RenderingContext"]
        } else {
            rt.webgl_proto
        };
        rt.alloc_obj(Some(p), ObjectKind::WebGL(node))
    };
    readonly(rt, obj, "canvas", this);
    rt.canvas_contexts.insert(node, (obj, kind));
    Ok(JsVal::Object(obj))
}

fn snapshot(rt: &mut JsRuntime, this: &JsVal) -> Result<Option<Vec<u8>>, JsVal> {
    let node = canvas_element(rt, this)?;
    rt.reset_canvas_buffers();
    if rt.doc.canvas_tainted.contains(&node) {
        return Err(throw_dom_exception(rt, 18, "SecurityError"));
    }
    // 2D exports encode the live surface directly. WebGL exports use the DOM.
    if rt.webgl_map.contains_key(&node) {
        rt.flush_canvas_source(node);
    }
    let surf = &rt.doc.canvas_surfaces[&node];
    if surf.width == 0 || surf.height == 0 {
        return Ok(None);
    }
    let png = if let Some(ctx) = rt.canvas2d_map.get(&node) {
        if ctx.surface.width == 0 || ctx.surface.height == 0 {
            return Ok(None);
        }
        ctx.surface.encode_png()
    } else if surf.rgba.is_empty() {
        RgbaImage::new(surf.width, surf.height).encode_png()
    } else {
        RgbaImage {
            width: surf.width,
            height: surf.height,
            data: surf.rgba.clone(),
        }
        .encode_png()
    };
    Ok(Some(png))
}

struct Bitmap<'a> {
    pixels: &'a [u8],
    width: u32,
    height: u32,
    tainted: bool,
    density: f32,
}

fn bitmap<'a>(
    doc: &'a Document,
    images: &'a HashMap<String, ImageResource>,
    node: NodeId,
) -> Option<Bitmap<'a>> {
    if let Some(s) = doc.canvas_surfaces.get(&node) {
        return Some(Bitmap {
            pixels: &s.rgba,
            width: s.width,
            height: s.height,
            tainted: doc.canvas_tainted.contains(&node),
            density: 1.,
        });
    }
    if let Some(s) = doc.media_surfaces.get(&node) {
        return Some(Bitmap {
            pixels: s.rgba.as_deref()?,
            width: s.width,
            height: s.height,
            tainted: s.tainted,
            density: 1.,
        });
    }
    let selected = doc.image_sources.get(&node)?;
    let image = images.get(selected.key())?;
    let default_img = image.default_image();
    Some(Bitmap {
        pixels: &default_img.data,
        width: default_img.width,
        height: default_img.height,
        tainted: image.tainted(),
        density: selected.density,
    })
}

fn draw_image(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ResultVal {
    let dest = canvas_id(rt, &this)?;
    let Some(source) = args.first().and_then(|v| unwrap_dom_node(rt, v)) else {
        return Err(rt.throw_str("TypeError: Expected an image source"));
    };
    if !rt
        .doc
        .as_element(source)
        .is_some_and(|e| matches!(e.tag_name.as_str(), "canvas" | "img" | "video" | "image"))
    {
        return Err(rt.throw_str("TypeError: Expected an image source"));
    }
    let count = match args.len() {
        3 => 2,
        5 => 4,
        9.. => 8,
        _ => return Err(rt.throw_str("TypeError: drawImage needs 3, 5 or 9 arguments")),
    };
    let mut p = [0.; 8];
    for (v, arg) in p.iter_mut().zip(&args[1..]) {
        *v = rt.number_checked(arg)? as f32;
    }
    if p.iter().any(|v| !v.is_finite()) {
        return Ok(JsVal::Undefined);
    }
    rt.reset_canvas_buffers();
    // Numeric coercions above can run script and redraw or resize the source.
    // A self-copy must sample the pixels from before this draw begins.
    rt.flush_canvas_source(source);
    let Some(b) = bitmap(&rt.doc, &rt.images, source) else {
        return Ok(JsVal::Undefined);
    };
    if b.width == 0 || b.height == 0 {
        return Err(throw_dom_exception(rt, 11, "InvalidStateError"));
    }
    let (w, h) = (b.width as f32, b.height as f32);
    let d = b.density;
    let mut src = [0., 0., w, h];
    let dst = match count {
        2 => [p[0], p[1], w / d, h / d],
        4 => [p[0], p[1], p[2], p[3]],
        _ => {
            src = [p[0] * d, p[1] * d, p[2] * d, p[3] * d];
            [p[4], p[5], p[6], p[7]]
        }
    };
    if src[2] == 0. || src[3] == 0. {
        return Ok(JsVal::Undefined);
    }
    let tainted = b.tainted;
    // Painting uses a separate immutable snapshot, including when the
    // source and destination refer to the same element.
    if let Some(c) = rt.canvas2d_map.get_mut(&dest) {
        c.draw_image(b.pixels, b.width, b.height, src, dst);
    }
    if tainted {
        rt.doc.canvas_tainted.insert(dest);
    }
    sync_canvas2d_to_dom(rt, dest);
    Ok(JsVal::Undefined)
}

pub(super) fn upload(
    rt: &mut JsRuntime,
    node: NodeId,
    fmt: u32,
    source: &JsVal,
) -> Result<(), JsVal> {
    rt.reset_canvas_buffers();
    if let Some(id) = unwrap_dom_node(rt, source) {
        rt.flush_canvas_source(id);
        if let Some(b) = bitmap(&rt.doc, &rt.images, id) {
            if b.tainted {
                return Err(throw_dom_exception(rt, 18, "SecurityError"));
            }
            if let Some(gl) = rt.webgl_map.get_mut(&node) {
                gl.tex_image_2d(b.width, b.height, fmt, Some(b.pixels));
            }
        }
    } else if let Some((w, h, arr)) = parts(rt, source)
        && let Some(bytes) = rt.extract_buffer_source(&arr)
        && let Some(gl) = rt.webgl_map.get_mut(&node)
    {
        gl.tex_image_2d(w, h, fmt, Some(&bytes));
    } else {
        return Err(rt.throw_str("TypeError: Expected an image source"));
    }
    Ok(())
}

pub(crate) fn parts(rt: &JsRuntime, value: &JsVal) -> Option<(u32, u32, JsVal)> {
    let &JsVal::Object(id) = value else {
        return None;
    };
    let obj = &rt.heap[id.0];
    if !matches!(obj.kind, ObjectKind::ImageData) {
        return None;
    }
    Some((
        obj.props.get("width")?.value.to_u32(),
        obj.props.get("height")?.value.to_u32(),
        obj.props.get("data")?.value.clone(),
    ))
}

pub(crate) fn image_obj(rt: &mut JsRuntime) -> ObjId {
    let proto = rt.dom_interfaces.get("ImageData").copied();
    rt.alloc_obj(proto, ObjectKind::ImageData)
}
pub(crate) fn init_image(rt: &mut JsRuntime, obj: ObjId, w: u32, h: u32, arr: JsVal) {
    readonly(rt, obj, "width", JsVal::Number(w as f64));
    readonly(rt, obj, "height", JsVal::Number(h as f64));
    readonly(rt, obj, "data", arr);
    readonly(rt, obj, "colorSpace", JsVal::str("srgb"));
    readonly(rt, obj, "pixelFormat", JsVal::str("rgba-unorm8"));
}

fn image_data(rt: &mut JsRuntime, w: u32, h: u32, arr: JsVal) -> JsVal {
    let obj = image_obj(rt);
    init_image(rt, obj, w, h, arr);
    JsVal::Object(obj)
}

fn allocate(rt: &mut JsRuntime, w: u32, h: u32, bytes: Vec<u8>) -> JsVal {
    let ta = rt.alloc_obj(
        Some(rt.dom_interfaces["Uint8ClampedArray"]),
        ObjectKind::TypedArray {
            kind: TypedKind::Uint8Clamped,
            view: crate::value::BufferView::fixed(bytes),
        },
    );
    image_data(rt, w, h, JsVal::Object(ta))
}

fn dimensions(rt: &mut JsRuntime, w: u32, h: u32) -> Result<usize, JsVal> {
    if w == 0 || h == 0 {
        return Err(throw_dom_exception(rt, 1, "IndexSizeError"));
    }
    let size = w as u64 * h as u64;
    if size > MAX_PIXELS {
        return Err(rt.throw_str("RangeError: ImageData exceeds the bitmap limit"));
    }
    Ok(size as usize * 4)
}

fn integer(rt: &mut JsRuntime, v: &JsVal) -> Result<i32, JsVal> {
    Ok(JsVal::Number(rt.number_checked(v)?).to_i32())
}

fn construct_image_data(rt: &mut JsRuntime, this: JsVal, a: &[JsVal]) -> ResultVal {
    if !matches!(this,JsVal::Object(id) if id!=rt.global_obj) || a.len() < 2 {
        return Err(rt.throw_str("TypeError: ImageData requires new and two arguments"));
    }
    if let JsVal::Object(id) = a[0]
        && let Some((kind, _, _, length)) = rt.typed_info(id)
    {
        if !matches!(kind, TypedKind::Uint8Clamped) {
            return Err(rt.throw_str("TypeError: Expected Uint8ClampedArray"));
        }
        if length == 0 || !length.is_multiple_of(4) {
            return Err(throw_dom_exception(rt, 11, "InvalidStateError"));
        }
        let w = integer(rt, &a[1])? as u32;
        if w == 0 || !(length / 4).is_multiple_of(w as usize) {
            return Err(throw_dom_exception(rt, 1, "IndexSizeError"));
        }
        let h = (length / 4 / w as usize) as u32;
        if let Some(v) = a.get(2)
            && !matches!(v, JsVal::Object(_) | JsVal::Undefined)
            && integer(rt, v)? as u32 != h
        {
            return Err(throw_dom_exception(rt, 1, "IndexSizeError"));
        }
        dimensions(rt, w, h)?;
        return Ok(image_data(rt, w, h, a[0].clone()));
    }
    let w = integer(rt, &a[0])? as u32;
    let h = integer(rt, &a[1])? as u32;
    let n = dimensions(rt, w, h)?;
    Ok(allocate(rt, w, h, vec![0; n]))
}

fn create_image_data(rt: &mut JsRuntime, this: JsVal, a: &[JsVal]) -> ResultVal {
    canvas_id(rt, &this)?;
    let (w, h) = if let Some((w, h, _)) = a.first().and_then(|v| parts(rt, v)) {
        (w, h)
    } else if a.len() >= 2 {
        (
            integer(rt, &a[0])?.unsigned_abs(),
            integer(rt, &a[1])?.unsigned_abs(),
        )
    } else {
        return Err(rt.throw_str("TypeError: Expected ImageData or dimensions"));
    };
    let n = dimensions(rt, w, h)?;
    Ok(allocate(rt, w, h, vec![0; n]))
}

fn get_image_data(rt: &mut JsRuntime, this: JsVal, a: &[JsVal]) -> ResultVal {
    let id = canvas_id(rt, &this)?;
    if a.len() < 4 {
        return Err(rt.throw_str("TypeError: Expected a source rectangle"));
    }
    let mut x = integer(rt, &a[0])?;
    let mut y = integer(rt, &a[1])?;
    let mut w = integer(rt, &a[2])?;
    let mut h = integer(rt, &a[3])?;
    if w == 0 || h == 0 {
        return Err(throw_dom_exception(rt, 1, "IndexSizeError"));
    }
    rt.reset_canvas_buffers();
    if rt.doc.canvas_tainted.contains(&id) {
        return Err(throw_dom_exception(rt, 18, "SecurityError"));
    }
    if w < 0 {
        x = x.saturating_add(w);
        w = w.saturating_abs()
    }
    if h < 0 {
        y = y.saturating_add(h);
        h = h.saturating_abs()
    }
    let (w, h) = (w as u32, h as u32);
    dimensions(rt, w, h)?;
    let bytes = rt.canvas2d_map[&id].get_image_data(x, y, w, h);
    Ok(allocate(rt, w, h, bytes))
}

fn put_image_data(rt: &mut JsRuntime, this: JsVal, a: &[JsVal]) -> ResultVal {
    let id = canvas_id(rt, &this)?;
    if a.len() != 3 && a.len() < 7 {
        return Err(rt.throw_str("TypeError: Expected 3 or 7 arguments"));
    }
    let Some((w, h, arr)) = parts(rt, &a[0]) else {
        return Err(rt.throw_str("TypeError: Expected ImageData"));
    };
    let dx = integer(rt, &a[1])?;
    let dy = integer(rt, &a[2])?;
    let dirty = if a.len() >= 7 {
        Some([
            integer(rt, &a[3])?,
            integer(rt, &a[4])?,
            integer(rt, &a[5])?,
            integer(rt, &a[6])?,
        ])
    } else {
        None
    };
    rt.reset_canvas_buffers();
    let JsVal::Object(ta) = arr else {
        return Err(throw_dom_exception(rt, 11, "InvalidStateError"));
    };
    if let Some((TypedKind::Uint8Clamped, buffer, byte_offset, length)) = rt.typed_info(ta)
        && let Some(bytes) = buffer.borrow().get(byte_offset..byte_offset + length)
        && let Some(c) = rt.canvas2d_map.get_mut(&id)
    {
        c.put_image_rect(bytes, w, h, (dx, dy), dirty);
    } else {
        return Err(throw_dom_exception(rt, 11, "InvalidStateError"));
    }
    sync_canvas2d_to_dom(rt, id);
    Ok(JsVal::Undefined)
}
