//! HTML drag & drop / clipboard `DataTransfer` and `ClipboardEvent` data.
//!
//! The clipboard variant is backed by real text/HTML payloads supplied by the
//! embedder or extracted from the live selection. No synthetic file support is
//! claimed: `files` is an empty `FileList`, `getAsFile()` returns null and
//! `DataTransferItemList.add(File)` returns null instead of inventing files.

use crate::events;
use crate::value::{JsVal, ObjId, ObjectKind};
use crate::vm::JsRuntime;
use crate::web_apis::idl;

const DT_ITEMS: &str = "@@dt_items";
const DT_LIST: &str = "@@dt_list";
const DT_FILES: &str = "@@dt_files";
const DT_WRITABLE: &str = "@@dt_writable";
const DT_MODIFIED: &str = "@@dt_modified";
const DT_DROP_EFFECT: &str = "@@dt_drop_effect";
const DT_EFFECT_ALLOWED: &str = "@@dt_effect_allowed";
const ITEM_KIND: &str = "@@dti_kind";
const ITEM_TYPE: &str = "@@dti_type";
const ITEM_DATA: &str = "@@dti_data";
const LIST_OWNER: &str = "@@dtl_owner";

const DROP_EFFECTS: &[&str] = &["none", "copy", "link", "move"];
const EFFECT_ALLOWED: &[&str] = &[
    "none",
    "copy",
    "copyLink",
    "copyMove",
    "link",
    "linkMove",
    "move",
    "all",
    "uninitialized",
];

type ValueResult = Result<JsVal, JsVal>;

fn hidden_bool(rt: &JsRuntime, id: ObjId, key: &str) -> bool {
    matches!(rt.get_hidden(id, key), Some(JsVal::Bool(true)))
}

fn hidden_string(rt: &JsRuntime, id: ObjId, key: &str) -> String {
    match rt.get_hidden(id, key) {
        Some(JsVal::Str(s)) => s.to_string(),
        _ => String::new(),
    }
}

fn brand(rt: &JsRuntime, id: ObjId) -> Option<&'static str> {
    rt.events.webidl.get(&id).copied()
}

pub(crate) fn is_transfer(rt: &JsRuntime, id: ObjId) -> bool {
    brand(rt, id) == Some("DataTransfer")
}

fn is_item(rt: &JsRuntime, id: ObjId) -> bool {
    brand(rt, id) == Some("DataTransferItem")
}

fn is_list(rt: &JsRuntime, id: ObjId) -> bool {
    brand(rt, id) == Some("DataTransferItemList")
}

/// Web IDL `format` normalization for `getData`/`setData`/`clearData`.
pub(crate) fn normalize_format(format: &str) -> String {
    let lower = format.to_ascii_lowercase();
    match lower.as_str() {
        "text" => String::from("text/plain"),
        "url" => String::from("text/uri-list"),
        _ => lower,
    }
}

fn item_ids(rt: &JsRuntime, dt: ObjId) -> Vec<ObjId> {
    let Some(JsVal::Object(arr)) = rt.get_hidden(dt, DT_ITEMS) else {
        return Vec::new();
    };
    match rt.heap.get(arr.0).map(|o| &o.kind) {
        Some(ObjectKind::Array(items)) => items
            .iter()
            .filter_map(|v| match v {
                JsVal::Object(id) => Some(*id),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn item_parts(rt: &JsRuntime, item: ObjId) -> Option<(String, String, String)> {
    if !is_item(rt, item) {
        return None;
    }
    Some((
        hidden_string(rt, item, ITEM_KIND),
        hidden_string(rt, item, ITEM_TYPE),
        hidden_string(rt, item, ITEM_DATA),
    ))
}

fn new_item(rt: &mut JsRuntime, kind: &str, mime: &str, data: &str) -> ObjId {
    let proto = rt
        .dom_interfaces
        .get("DataTransferItem")
        .copied()
        .unwrap_or(rt.object_proto);
    let item = rt.alloc_obj(Some(proto), ObjectKind::Ordinary);
    rt.events.webidl.insert(item, "DataTransferItem");
    rt.set_hidden(item, ITEM_KIND, JsVal::str(kind));
    rt.set_hidden(item, ITEM_TYPE, JsVal::str(mime));
    rt.set_hidden(item, ITEM_DATA, JsVal::str(data));
    item
}

fn sync_list(rt: &mut JsRuntime, dt: ObjId, items: &[ObjId]) {
    let Some(JsVal::Object(list)) = rt.get_hidden(dt, DT_LIST) else {
        return;
    };
    let keys: Vec<String> = rt.heap[list.0]
        .props
        .keys()
        .filter(|k| !k.is_empty() && k.bytes().all(|b| b.is_ascii_digit()))
        .map(|k| k.to_string())
        .collect();
    for key in keys {
        rt.heap[list.0].props.remove(key.as_str());
    }
    rt.heap[list.0].invalidate_shape();
    for (i, item) in items.iter().enumerate() {
        rt.set_hidden(list, &i.to_string(), JsVal::Object(*item));
    }
}

fn store_items(rt: &mut JsRuntime, dt: ObjId, items: Vec<ObjId>) {
    let arr = rt.alloc_array(items.iter().copied().map(JsVal::Object).collect());
    rt.set_hidden(dt, DT_ITEMS, JsVal::Object(arr));
    sync_list(rt, dt, &items);
}

fn init_transfer(rt: &mut JsRuntime, dt: ObjId, writable: bool) {
    rt.events.webidl.insert(dt, "DataTransfer");
    let items = rt.alloc_array(Vec::new());
    rt.set_hidden(dt, DT_ITEMS, JsVal::Object(items));
    rt.set_hidden(dt, DT_WRITABLE, JsVal::Bool(writable));
    rt.set_hidden(dt, DT_MODIFIED, JsVal::Bool(false));
    rt.set_hidden(dt, DT_DROP_EFFECT, JsVal::str("none"));
    rt.set_hidden(dt, DT_EFFECT_ALLOWED, JsVal::str("uninitialized"));
    let list_proto = rt
        .dom_interfaces
        .get("DataTransferItemList")
        .copied()
        .unwrap_or(rt.object_proto);
    let list = rt.alloc_obj(Some(list_proto), ObjectKind::Ordinary);
    rt.events.webidl.insert(list, "DataTransferItemList");
    rt.set_hidden(list, LIST_OWNER, JsVal::Object(dt));
    rt.set_hidden(dt, DT_LIST, JsVal::Object(list));
}

/// Creates a new DataTransfer store. Trusted copy/cut events are writable;
/// paste events and their InputEvent payloads are read-only.
pub(crate) fn new_transfer(rt: &mut JsRuntime, writable: bool) -> ObjId {
    let proto = rt
        .dom_interfaces
        .get("DataTransfer")
        .copied()
        .unwrap_or(rt.object_proto);
    let dt = rt.alloc_obj(Some(proto), ObjectKind::Ordinary);
    init_transfer(rt, dt, writable);
    dt
}

pub(crate) fn is_writable(rt: &JsRuntime, dt: ObjId) -> bool {
    hidden_bool(rt, dt, DT_WRITABLE)
}

pub(crate) fn is_modified(rt: &JsRuntime, dt: ObjId) -> bool {
    hidden_bool(rt, dt, DT_MODIFIED)
}

fn mark_modified(rt: &mut JsRuntime, dt: ObjId) {
    rt.set_hidden(dt, DT_MODIFIED, JsVal::Bool(true));
}

/// Writes item data ignoring the mode (used to seed trusted event payloads).
pub(crate) fn seed_data(rt: &mut JsRuntime, dt: ObjId, format: &str, data: &str) {
    if data.is_empty() {
        return;
    }
    let mime = normalize_format(format);
    let items = item_ids(rt, dt);
    for &item in &items {
        if item_parts(rt, item)
            .is_some_and(|(kind, ty, _)| kind == "string" && ty == mime)
        {
            rt.set_hidden(item, ITEM_DATA, JsVal::str(data));
            sync_list(rt, dt, &items);
            return;
        }
    }
    let item = new_item(rt, "string", &mime, data);
    let mut items = items;
    items.push(item);
    store_items(rt, dt, items);
}

pub(crate) fn seed_text(rt: &mut JsRuntime, dt: ObjId, plain: &str, html: Option<&str>) {
    seed_data(rt, dt, "text/plain", plain);
    if let Some(html) = html.filter(|s| !s.is_empty()) {
        seed_data(rt, dt, "text/html", html);
    }
}

/// Creates a read-only DataTransfer containing a clipboard text payload
/// (used for `InputEvent.dataTransfer` and trusted paste events).
pub(crate) fn text_transfer(rt: &mut JsRuntime, plain: &str, html: Option<&str>) -> ObjId {
    let dt = new_transfer(rt, false);
    seed_text(rt, dt, plain, html);
    dt
}

pub(crate) fn get_data_raw(rt: &JsRuntime, dt: ObjId, format: &str) -> String {
    let mime = normalize_format(format);
    for item in item_ids(rt, dt) {
        if let Some((kind, ty, data)) = item_parts(rt, item)
            && kind == "string"
            && ty == mime
        {
            return data;
        }
    }
    String::new()
}

fn set_data_impl(rt: &mut JsRuntime, dt: ObjId, format: &str, data: &str) -> bool {
    if !is_writable(rt, dt) {
        return false;
    }
    let mime = normalize_format(format);
    if mime.is_empty() {
        return true;
    }
    mark_modified(rt, dt);
    let mut items = item_ids(rt, dt);
    let found = items.iter().position(|&item| {
        item_parts(rt, item).is_some_and(|(kind, ty, _)| kind == "string" && ty == mime)
    });
    if data.is_empty() {
        if let Some(index) = found {
            items.remove(index);
            store_items(rt, dt, items);
        }
        return true;
    }
    if let Some(index) = found {
        rt.set_hidden(items[index], ITEM_DATA, JsVal::str(data));
        sync_list(rt, dt, &items);
    } else {
        let item = new_item(rt, "string", &mime, data);
        items.push(item);
        store_items(rt, dt, items);
    }
    true
}

fn clear_data_impl(rt: &mut JsRuntime, dt: ObjId, format: Option<&str>) -> bool {
    if !is_writable(rt, dt) {
        return false;
    }
    mark_modified(rt, dt);
    let mut items = item_ids(rt, dt);
    match format {
        None => {
            items.retain(|&item| {
                item_parts(rt, item).is_none_or(|(kind, _, _)| kind != "string")
            });
            store_items(rt, dt, items);
        }
        Some(format) => {
            let mime = normalize_format(format);
            if mime.is_empty() {
                return true;
            }
            items.retain(|&item| {
                item_parts(rt, item)
                    .is_none_or(|(kind, ty, _)| !(kind == "string" && ty == mime))
            });
            store_items(rt, dt, items);
        }
    }
    true
}

fn require_dt(rt: &mut JsRuntime, this: &JsVal) -> Result<ObjId, JsVal> {
    match this {
        JsVal::Object(id) if is_transfer(rt, *id) => Ok(*id),
        _ => Err(rt.throw_str("TypeError: Illegal invocation")),
    }
}

fn require_item(rt: &mut JsRuntime, this: &JsVal) -> Result<ObjId, JsVal> {
    match this {
        JsVal::Object(id) if is_item(rt, *id) => Ok(*id),
        _ => Err(rt.throw_str("TypeError: Illegal invocation")),
    }
}

fn require_list(rt: &mut JsRuntime, this: &JsVal) -> Result<(ObjId, ObjId), JsVal> {
    let JsVal::Object(list) = this else {
        return Err(rt.throw_str("TypeError: Illegal invocation"));
    };
    if !is_list(rt, *list) {
        return Err(rt.throw_str("TypeError: Illegal invocation"));
    }
    let Some(JsVal::Object(dt)) = rt.get_hidden(*list, LIST_OWNER) else {
        return Err(rt.throw_str("TypeError: Illegal invocation"));
    };
    Ok((*list, dt))
}

fn transfer_ctor(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> ValueResult {
    let Some(id) = (match this {
        JsVal::Object(id)
            if id != rt.global_obj
                && rt
                    .active_calls
                    .last()
                    .is_some_and(|call| call.is_constructor) =>
        {
            Some(id)
        }
        _ => None,
    }) else {
        return Err(rt.throw_str("TypeError: DataTransfer requires new"));
    };
    init_transfer(rt, id, true);
    Ok(JsVal::Object(id))
}

fn illegal_ctor(rt: &mut JsRuntime, _: JsVal, _: &[JsVal]) -> ValueResult {
    Err(rt.throw_str("TypeError: Illegal constructor"))
}

fn get_data(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ValueResult {
    let dt = require_dt(rt, &this)?;
    let Some(format) = args.first() else {
        return Err(rt.throw_str("TypeError: 1 argument required"));
    };
    let format = rt.checked_text(format)?.to_string();
    Ok(JsVal::str(get_data_raw(rt, dt, &format)))
}

fn set_data(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ValueResult {
    let dt = require_dt(rt, &this)?;
    if args.len() < 2 {
        return Err(rt.throw_str("TypeError: 2 arguments required"));
    }
    let format = rt.checked_text(&args[0])?.to_string();
    let data = rt.checked_text(&args[1])?.to_string();
    set_data_impl(rt, dt, &format, &data);
    Ok(JsVal::Undefined)
}

fn clear_data(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ValueResult {
    let dt = require_dt(rt, &this)?;
    let format = match args.first() {
        None | Some(JsVal::Undefined) => None,
        Some(v) => Some(rt.checked_text(v)?.to_string()),
    };
    clear_data_impl(rt, dt, format.as_deref());
    Ok(JsVal::Undefined)
}

fn types_getter(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> ValueResult {
    let dt = require_dt(rt, &this)?;
    let items = item_ids(rt, dt);
    let mut types: Vec<JsVal> = Vec::new();
    let mut has_files = false;
    for item in items {
        let Some((kind, ty, _)) = item_parts(rt, item) else {
            continue;
        };
        if kind == "file" {
            has_files = true;
            continue;
        }
        if !types.iter().any(|v| matches!(v, JsVal::Str(s) if &**s == ty.as_str())) {
            types.push(JsVal::str(&ty));
        }
    }
    if has_files {
        types.push(JsVal::str("Files"));
    }
    Ok(JsVal::Object(rt.alloc_frozen_array(types)))
}

fn items_getter(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> ValueResult {
    let dt = require_dt(rt, &this)?;
    match rt.get_hidden(dt, DT_LIST) {
        Some(JsVal::Object(list)) => Ok(JsVal::Object(list)),
        _ => Ok(JsVal::Null),
    }
}

fn files_getter(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> ValueResult {
    let dt = require_dt(rt, &this)?;
    if let Some(JsVal::Object(files)) = rt.get_hidden(dt, DT_FILES) {
        return Ok(JsVal::Object(files));
    }
    let files = crate::blob::alloc_file_list(rt, 0);
    rt.set_hidden(dt, DT_FILES, JsVal::Object(files));
    Ok(JsVal::Object(files))
}

fn drop_effect_getter(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> ValueResult {
    let dt = require_dt(rt, &this)?;
    Ok(JsVal::str(hidden_string(rt, dt, DT_DROP_EFFECT)))
}

fn drop_effect_setter(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ValueResult {
    let dt = require_dt(rt, &this)?;
    let value = match args.first() {
        None | Some(JsVal::Undefined) => String::from("none"),
        Some(v) => rt.checked_text(v)?.to_string(),
    };
    if !DROP_EFFECTS.contains(&value.as_str()) {
        return Err(rt.throw_str("TypeError: invalid dropEffect"));
    }
    rt.set_hidden(dt, DT_DROP_EFFECT, JsVal::str(&value));
    Ok(JsVal::Undefined)
}

fn effect_allowed_getter(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> ValueResult {
    let dt = require_dt(rt, &this)?;
    Ok(JsVal::str(hidden_string(rt, dt, DT_EFFECT_ALLOWED)))
}

fn effect_allowed_setter(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ValueResult {
    let dt = require_dt(rt, &this)?;
    let value = match args.first() {
        None | Some(JsVal::Undefined) => String::from("uninitialized"),
        Some(v) => rt.checked_text(v)?.to_string(),
    };
    if !EFFECT_ALLOWED.contains(&value.as_str()) {
        return Err(rt.throw_str("TypeError: invalid effectAllowed"));
    }
    rt.set_hidden(dt, DT_EFFECT_ALLOWED, JsVal::str(&value));
    Ok(JsVal::Undefined)
}

fn item_kind_getter(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> ValueResult {
    let item = require_item(rt, &this)?;
    Ok(JsVal::str(hidden_string(rt, item, ITEM_KIND)))
}

fn item_type_getter(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> ValueResult {
    let item = require_item(rt, &this)?;
    Ok(JsVal::str(hidden_string(rt, item, ITEM_TYPE)))
}

fn item_get_as_string(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ValueResult {
    let item = require_item(rt, &this)?;
    let Some(JsVal::Object(callback)) = args.first() else {
        return Err(rt.throw_str("TypeError: callback must be a function"));
    };
    if !rt.is_callable(*callback) {
        return Err(rt.throw_str("TypeError: callback must be a function"));
    }
    let kind = hidden_string(rt, item, ITEM_KIND);
    if kind != "string" {
        return Ok(JsVal::Undefined);
    }
    let data = hidden_string(rt, item, ITEM_DATA);
    rt.enqueue_callback_value(*callback, JsVal::str(&data));
    Ok(JsVal::Undefined)
}

fn item_get_as_file(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> ValueResult {
    let _ = require_item(rt, &this)?;
    Ok(JsVal::Null)
}

fn list_length_getter(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> ValueResult {
    let (_, dt) = require_list(rt, &this)?;
    Ok(JsVal::Number(item_ids(rt, dt).len() as f64))
}

fn list_item(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ValueResult {
    let (_, dt) = require_list(rt, &this)?;
    let index = args.first().map(JsVal::to_u32).unwrap_or(0) as usize;
    Ok(item_ids(rt, dt)
        .get(index)
        .map(|&item| JsVal::Object(item))
        .unwrap_or(JsVal::Null))
}

fn list_add(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ValueResult {
    let (_, dt) = require_list(rt, &this)?;
    if !is_writable(rt, dt) {
        return Err(crate::web_apis::throw_dom_exception(
            rt,
            7,
            "NoModificationAllowedError",
        ));
    }
    let (Some(data_arg), Some(type_arg)) = (args.first(), args.get(1)) else {
        // File overload: file items are not supported, so nothing is added.
        return Ok(JsVal::Null);
    };
    let mime = rt.checked_text(type_arg)?.to_string();
    if mime.is_empty() {
        return Err(rt.throw_str("TypeError: type must not be empty"));
    }
    let data = rt.checked_text(data_arg)?.to_string();
    let mime = normalize_format(&mime);
    let item = new_item(rt, "string", &mime, &data);
    let mut items = item_ids(rt, dt);
    items.push(item);
    store_items(rt, dt, items);
    mark_modified(rt, dt);
    Ok(JsVal::Object(item))
}

fn list_remove(rt: &mut JsRuntime, this: JsVal, args: &[JsVal]) -> ValueResult {
    let (_, dt) = require_list(rt, &this)?;
    let Some(index) = args.first() else {
        return Err(rt.throw_str("TypeError: 1 argument required"));
    };
    if !is_writable(rt, dt) {
        return Err(crate::web_apis::throw_dom_exception(
            rt,
            7,
            "NoModificationAllowedError",
        ));
    }
    let index = JsVal::Number(rt.number_checked(index)?).to_u32() as usize;
    let mut items = item_ids(rt, dt);
    if index >= items.len() {
        return Err(crate::web_apis::throw_dom_exception(
            rt,
            1,
            "IndexSizeError",
        ));
    }
    items.remove(index);
    store_items(rt, dt, items);
    mark_modified(rt, dt);
    Ok(JsVal::Undefined)
}

fn list_clear(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> ValueResult {
    let (_, dt) = require_list(rt, &this)?;
    if !is_writable(rt, dt) {
        return Err(crate::web_apis::throw_dom_exception(
            rt,
            7,
            "NoModificationAllowedError",
        ));
    }
    store_items(rt, dt, Vec::new());
    mark_modified(rt, dt);
    Ok(JsVal::Undefined)
}

fn list_iter(rt: &mut JsRuntime, this: JsVal, _: &[JsVal]) -> ValueResult {
    let (_, dt) = require_list(rt, &this)?;
    let items = item_ids(rt, dt)
        .into_iter()
        .map(JsVal::Object)
        .collect();
    Ok(JsVal::Object(rt.alloc_iterator(items)))
}

fn accessor(
    rt: &mut JsRuntime,
    proto: ObjId,
    key: &'static str,
    getter_name: &'static str,
    getter: crate::value::NativeFn,
) {
    let get = rt.alloc_native_fn(getter_name, getter);
    rt.heap[get.0].constructible = false;
    rt.heap[proto.0].accessor(key, get, true, true);
}

fn mutable_accessor(
    rt: &mut JsRuntime,
    proto: ObjId,
    key: &'static str,
    getter_name: &'static str,
    getter: crate::value::NativeFn,
    setter_name: &'static str,
    setter: crate::value::NativeFn,
) {
    let get = rt.alloc_native_fn(getter_name, getter);
    let set = rt.alloc_native_fn(setter_name, setter);
    rt.heap[get.0].constructible = false;
    rt.heap[set.0].constructible = false;
    rt.heap[proto.0].accessor(key, get, true, true);
    rt.heap[proto.0].accessor(key, set, false, true);
}

pub(crate) fn install(rt: &mut JsRuntime) {
    let (_, dt_proto) = crate::channels::interface(rt, "DataTransfer", transfer_ctor, false);
    let (_, item_proto) =
        crate::channels::interface(rt, "DataTransferItem", illegal_ctor, false);
    let (_, list_proto) =
        crate::channels::interface(rt, "DataTransferItemList", illegal_ctor, false);

    mutable_accessor(
        rt,
        dt_proto,
        "dropEffect",
        "get dropEffect",
        drop_effect_getter,
        "set dropEffect",
        drop_effect_setter,
    );
    mutable_accessor(
        rt,
        dt_proto,
        "effectAllowed",
        "get effectAllowed",
        effect_allowed_getter,
        "set effectAllowed",
        effect_allowed_setter,
    );
    accessor(rt, dt_proto, "items", "get items", items_getter);
    accessor(rt, dt_proto, "types", "get types", types_getter);
    accessor(rt, dt_proto, "files", "get files", files_getter);
    rt.set_native_method(dt_proto, "getData", get_data);
    rt.set_native_method(dt_proto, "setData", set_data);
    rt.set_native_method(dt_proto, "clearData", clear_data);

    accessor(rt, item_proto, "kind", "get kind", item_kind_getter);
    accessor(rt, item_proto, "type", "get type", item_type_getter);
    rt.set_native_method(item_proto, "getAsString", item_get_as_string);
    rt.set_native_method(item_proto, "getAsFile", item_get_as_file);

    accessor(rt, list_proto, "length", "get length", list_length_getter);
    rt.set_native_method(list_proto, "item", list_item);
    rt.set_native_method(list_proto, "add", list_add);
    rt.set_native_method(list_proto, "remove", list_remove);
    rt.set_native_method(list_proto, "clear", list_clear);
    rt.set_native_method(list_proto, "@@iterator", list_iter);

    idl::finish(
        rt,
        "DataTransfer",
        None,
        0,
        "getData",
        "setData",
    );
    idl::finish(
        rt,
        "DataTransferItem",
        None,
        0,
        "getAsString",
        "",
    );
    idl::finish(
        rt,
        "DataTransferItemList",
        None,
        0,
        "item add remove",
        "",
    );
}

/// Blueprint for a trusted ClipboardEvent payload. The caller keeps ownership
/// of the event and decides default actions after dispatch returns.
pub(crate) fn dispatch_event(
    rt: &mut JsRuntime,
    ty: &str,
    target: Option<ferrum_html::NodeId>,
    dt: ObjId,
) -> bool {
    let ev = events::create_as(rt, "ClipboardEvent", ty, true);
    rt.set_prop_raw(ev, "bubbles", JsVal::Bool(true));
    rt.set_prop_raw(ev, "cancelable", JsVal::Bool(true));
    rt.set_prop_raw(ev, "composed", JsVal::Bool(true));
    rt.set_prop_raw(ev, "clipboardData", JsVal::Object(dt));
    rt.with_canvas_batch(|rt| events::dispatch_dom(rt, target, ev))
}

