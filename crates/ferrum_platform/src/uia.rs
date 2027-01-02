//! Cross-platform accessibility snapshot types and native Windows UI Automation
//! (`IRawElementProviderSimple`, `IRawElementProviderFragment`,
//! `IRawElementProviderFragmentRoot`) COM server implementation.
//!
//! All Win32/COM/UIA FFI stays strictly inside this module in `ferrum_platform`.

/// Cross-platform UI Automation control role mapping independent of DOM crates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiaRole {
    Document,
    Pane,
    Group,
    Banner,
    Navigation,
    Main,
    Complementary,
    ContentInfo,
    Region,
    Search,
    Form,
    Heading,
    Paragraph,
    Link,
    Button,
    CheckBox,
    Radio,
    TextBox,
    SearchBox,
    ComboBox,
    ListBox,
    Option,
    List,
    ListItem,
    Table,
    Row,
    Cell,
    ColumnHeader,
    RowHeader,
    Image,
    Dialog,
    Alert,
    Status,
    ProgressBar,
    Slider,
    Meter,
    Separator,
    Menu,
    MenuItem,
    TabList,
    Tab,
    TabPanel,
    Tree,
    TreeItem,
    Toolbar,
    Article,
    Text,
}

impl UiaRole {
    #[cfg(target_os = "windows")]
    const fn control_type_id(self) -> i32 {
        match self {
            Self::Document => 50030,     // UIA_DocumentControlTypeId
            Self::Pane | Self::Main | Self::Region | Self::Article | Self::TabPanel => 50033, // UIA_PaneControlTypeId
            Self::Group
            | Self::Banner
            | Self::Navigation
            | Self::Complementary
            | Self::ContentInfo
            | Self::Search
            | Self::Form => 50026, // UIA_GroupControlTypeId
            Self::Heading | Self::Paragraph | Self::Text => 50020, // UIA_TextControlTypeId
            Self::Link => 50005,         // UIA_HyperlinkControlTypeId
            Self::Button => 50000,       // UIA_ButtonControlTypeId
            Self::CheckBox => 50002,     // UIA_CheckBoxControlTypeId
            Self::Radio => 50013,        // UIA_RadioButtonControlTypeId
            Self::TextBox | Self::SearchBox => 50004, // UIA_EditControlTypeId
            Self::ComboBox => 50003,     // UIA_ComboBoxControlTypeId
            Self::ListBox | Self::List => 50008, // UIA_ListControlTypeId
            Self::Option | Self::ListItem => 50007, // UIA_ListItemControlTypeId
            Self::Table => 50036,        // UIA_TableControlTypeId
            Self::Row => 50029,          // UIA_DataItemControlTypeId
            Self::Cell => 50029,         // UIA_DataItemControlTypeId
            Self::ColumnHeader | Self::RowHeader => 50035, // UIA_HeaderItemControlTypeId
            Self::Image => 50006,        // UIA_ImageControlTypeId
            Self::Dialog => 50032,       // UIA_WindowControlTypeId
            Self::Alert | Self::Status => 50017, // UIA_StatusBarControlTypeId
            Self::ProgressBar | Self::Meter => 50012, // UIA_ProgressBarControlTypeId
            Self::Slider => 50015,       // UIA_SliderControlTypeId
            Self::Separator => 50038,    // UIA_SeparatorControlTypeId
            Self::Menu => 50009,         // UIA_MenuControlTypeId
            Self::MenuItem => 50011,     // UIA_MenuItemControlTypeId
            Self::TabList => 50018,      // UIA_TabControlTypeId
            Self::Tab => 50019,          // UIA_TabItemControlTypeId
            Self::Tree => 50023,         // UIA_TreeControlTypeId
            Self::TreeItem => 50024,     // UIA_TreeItemControlTypeId
            Self::Toolbar => 50021,      // UIA_ToolBarControlTypeId
        }
    }
}

/// Pure-data accessibility node exported to the OS automation bridge.
#[derive(Debug, Clone)]
pub struct UiaNode {
    pub id: u32,
    pub role: UiaRole,
    pub name: String,
    pub description: String,
    pub value: String,
    pub heading_level: u8,
    /// Bounding rectangle in client CSS/window coordinates (`x, y, w, h`).
    pub bounds: (f32, f32, f32, f32),
    pub disabled: bool,
    pub focused: bool,
    pub focusable: bool,
    pub required: bool,
    pub readonly: bool,
    pub hidden: bool,
    pub is_dialog: bool,
    pub parent: Option<u32>,
    pub children: Vec<u32>,
}

/// Thread-safe snapshot of the active document's accessibility tree.
#[derive(Debug, Clone, Default)]
pub struct UiaSnapshot {
    pub nodes: Vec<UiaNode>,
    pub root: u32,
    pub focused: Option<u32>,
    pub generation: u64,
}

impl UiaSnapshot {
    pub fn node(&self, id: u32) -> Option<&UiaNode> {
        self.nodes.get(id as usize).filter(|n| n.id == id).or_else(|| {
            self.nodes.iter().find(|n| n.id == id)
        })
    }

    /// Deepest visible node containing client coordinate `(x, y)`.
    pub fn hit_test(&self, x: f32, y: f32) -> Option<u32> {
        let root = self.node(self.root)?;
        if root.hidden {
            return None;
        }
        let mut best = self.root;
        self.hit_test_rec(self.root, x, y, &mut best);
        Some(best)
    }

    fn hit_test_rec(&self, id: u32, x: f32, y: f32, best: &mut u32) {
        let Some(node) = self.node(id) else {
            return;
        };
        if node.hidden {
            return;
        }
        let (bx, by, bw, bh) = node.bounds;
        if bw > 0.0 && bh > 0.0 && x >= bx && x <= bx + bw && y >= by && y <= by + bh {
            *best = id;
        }
        for &child_id in &node.children {
            self.hit_test_rec(child_id, x, y, best);
        }
    }
}

#[cfg(target_os = "windows")]
pub(crate) mod win32 {
    #![allow(non_snake_case, non_camel_case_types)]

    use super::{UiaNode, UiaSnapshot};
    use std::ffi::c_void;
    use std::ptr::null_mut;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::{Arc, OnceLock};

    pub(crate) const WM_GETOBJECT: u32 = 0x003D;
    pub(crate) const UIA_ROOT_OBJECT_ID: i32 = -25;

    const S_OK: i32 = 0;
    const E_NOINTERFACE: i32 = 0x8000_4002u32 as i32;
    const E_POINTER: i32 = 0x8000_4003u32 as i32;
    const E_OUTOFMEMORY: i32 = 0x8007_000Eu32 as i32;

    const VT_EMPTY: u16 = 0;
    const VT_I4: u16 = 3;
    const VT_BSTR: u16 = 8;
    const VT_BOOL: u16 = 11;

    const VARIANT_TRUE: i16 = -1;
    const VARIANT_FALSE: i16 = 0;

    const PROVIDER_OPTIONS_SERVER_SIDE: i32 = 0x0000_0002;

    const NAV_PARENT: i32 = 0;
    const NAV_NEXT_SIBLING: i32 = 1;
    const NAV_PREV_SIBLING: i32 = 2;
    const NAV_FIRST_CHILD: i32 = 3;
    const NAV_LAST_CHILD: i32 = 4;

    const UIA_CONTROL_TYPE_PROPERTY_ID: i32 = 30003;
    const UIA_NAME_PROPERTY_ID: i32 = 30005;
    const UIA_HAS_KEYBOARD_FOCUS_PROPERTY_ID: i32 = 30008;
    const UIA_IS_KEYBOARD_FOCUSABLE_PROPERTY_ID: i32 = 30009;
    const UIA_IS_ENABLED_PROPERTY_ID: i32 = 30010;
    const UIA_AUTOMATION_ID_PROPERTY_ID: i32 = 30011;
    const UIA_IS_CONTROL_ELEMENT_PROPERTY_ID: i32 = 30016;
    const UIA_IS_CONTENT_ELEMENT_PROPERTY_ID: i32 = 30017;
    const UIA_IS_OFFSCREEN_PROPERTY_ID: i32 = 30022;
    const UIA_IS_REQUIRED_FOR_FORM_PROPERTY_ID: i32 = 30025;
    const UIA_VALUE_VALUE_PROPERTY_ID: i32 = 30045;
    const UIA_VALUE_IS_READ_ONLY_PROPERTY_ID: i32 = 30046;
    const UIA_FULL_DESCRIPTION_PROPERTY_ID: i32 = 30159;
    const UIA_HEADING_LEVEL_PROPERTY_ID: i32 = 30173;
    const UIA_IS_DIALOG_PROPERTY_ID: i32 = 30174;
    const HEADING_LEVEL_NONE: i32 = 80050;

    type HWND = *mut c_void;
    type HMODULE = *mut c_void;

    #[repr(C)]
    #[derive(Clone, Copy, PartialEq, Eq)]
    struct Guid {
        data1: u32,
        data2: u16,
        data3: u16,
        data4: [u8; 8],
    }

    const IID_IUNKNOWN: Guid = Guid {
        data1: 0x0000_0000,
        data2: 0x0000,
        data3: 0x0000,
        data4: [0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46],
    };
    const IID_IRAW_ELEMENT_PROVIDER_SIMPLE: Guid = Guid {
        data1: 0xD6DD_68D1,
        data2: 0x86FD,
        data3: 0x4332,
        data4: [0x86, 0x66, 0x9A, 0xBE, 0xDE, 0xA2, 0xD2, 0x4C],
    };
    const IID_IRAW_ELEMENT_PROVIDER_FRAGMENT: Guid = Guid {
        data1: 0xF706_3DA8,
        data2: 0x8359,
        data3: 0x439C,
        data4: [0x92, 0x97, 0xBB, 0xC5, 0x29, 0x9A, 0x7D, 0x87],
    };
    const IID_IRAW_ELEMENT_PROVIDER_FRAGMENT_ROOT: Guid = Guid {
        data1: 0x620C_E2A5,
        data2: 0xAB8F,
        data3: 0x40A9,
        data4: [0x86, 0xCB, 0xDE, 0x3C, 0x75, 0x59, 0x9B, 0x58],
    };

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct UiaRect {
        left: f64,
        top: f64,
        width: f64,
        height: f64,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct Variant {
        vt: u16,
        reserved1: u16,
        reserved2: u16,
        reserved3: u16,
        data: [u64; 2],
    }

    impl Variant {
        fn empty() -> Self {
            Self {
                vt: VT_EMPTY,
                reserved1: 0,
                reserved2: 0,
                reserved3: 0,
                data: [0; 2],
            }
        }
        fn from_i4(val: i32) -> Self {
            Self {
                vt: VT_I4,
                reserved1: 0,
                reserved2: 0,
                reserved3: 0,
                data: [val as u32 as u64, 0],
            }
        }
        fn from_bool(val: bool) -> Self {
            let vb = if val { VARIANT_TRUE } else { VARIANT_FALSE };
            Self {
                vt: VT_BOOL,
                reserved1: 0,
                reserved2: 0,
                reserved3: 0,
                data: [vb as u16 as u64, 0],
            }
        }
        unsafe fn from_str(s: &str) -> Self {
            let utf16: Vec<u16> = s.encode_utf16().collect();
            let bstr = unsafe { SysAllocStringLen(utf16.as_ptr(), utf16.len() as u32) };
            if bstr.is_null() {
                return Self::empty();
            }
            Self {
                vt: VT_BSTR,
                reserved1: 0,
                reserved2: 0,
                reserved3: 0,
                data: [bstr as usize as u64, 0],
            }
        }
    }

    #[repr(C)]
    struct Point {
        x: i32,
        y: i32,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LoadLibraryW(lpLibFileName: *const u16) -> HMODULE;
        fn GetProcAddress(hModule: HMODULE, lpProcName: *const u8) -> *mut c_void;
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn ClientToScreen(hWnd: HWND, lpPoint: *mut Point) -> i32;
    }

    #[link(name = "oleaut32")]
    unsafe extern "system" {
        fn SysAllocStringLen(str_in: *const u16, ui: u32) -> *mut u16;
        fn SafeArrayCreateVector(vt: u16, l_lbound: i32, c_elements: u32) -> *mut c_void;
        fn SafeArrayPutElement(
            psa: *mut c_void,
            rg_indices: *const i32,
            pv: *mut c_void,
        ) -> i32;
    }

    struct UiaCoreFns {
        return_raw: unsafe extern "system" fn(HWND, usize, isize, *mut c_void) -> isize,
        host_from_hwnd: unsafe extern "system" fn(HWND, *mut *mut c_void) -> i32,
    }

    fn load_uia_core() -> Option<&'static UiaCoreFns> {
        static CACHE: OnceLock<Option<UiaCoreFns>> = OnceLock::new();
        CACHE
            .get_or_init(|| unsafe {
                let name: Vec<u16> = "uiautomationcore.dll\0".encode_utf16().collect();
                let module = LoadLibraryW(name.as_ptr());
                if module.is_null() {
                    return None;
                }
                let p_ret = GetProcAddress(module, b"UiaReturnRawElementProvider\0".as_ptr());
                let p_host = GetProcAddress(module, b"UiaHostProviderFromHwnd\0".as_ptr());
                if p_ret.is_null() || p_host.is_null() {
                    return None;
                }
                Some(UiaCoreFns {
                    return_raw: std::mem::transmute(p_ret),
                    host_from_hwnd: std::mem::transmute(p_host),
                })
            })
            .as_ref()
    }

    #[repr(C)]
    struct SimpleVtbl {
        query_interface:
            unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> i32,
        add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
        release: unsafe extern "system" fn(*mut c_void) -> u32,
        get_provider_options: unsafe extern "system" fn(*mut c_void, *mut i32) -> i32,
        get_pattern_provider:
            unsafe extern "system" fn(*mut c_void, i32, *mut *mut c_void) -> i32,
        get_property_value: unsafe extern "system" fn(*mut c_void, i32, *mut Variant) -> i32,
        get_host_raw_element_provider:
            unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> i32,
    }

    #[repr(C)]
    struct FragmentVtbl {
        query_interface:
            unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> i32,
        add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
        release: unsafe extern "system" fn(*mut c_void) -> u32,
        navigate: unsafe extern "system" fn(*mut c_void, i32, *mut *mut c_void) -> i32,
        get_runtime_id: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> i32,
        get_bounding_rectangle: unsafe extern "system" fn(*mut c_void, *mut UiaRect) -> i32,
        get_embedded_fragment_roots:
            unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> i32,
        set_focus: unsafe extern "system" fn(*mut c_void) -> i32,
        get_fragment_root: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> i32,
    }

    #[repr(C)]
    struct FragmentRootVtbl {
        query_interface:
            unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> i32,
        add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
        release: unsafe extern "system" fn(*mut c_void) -> u32,
        element_provider_from_point:
            unsafe extern "system" fn(*mut c_void, f64, f64, *mut *mut c_void) -> i32,
        get_focus: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> i32,
    }

    /// Multi-interface COM object exposing Simple (offset 0), Fragment (offset 8),
    /// and FragmentRoot (offset 16, root node only).
    #[repr(C)]
    struct UiaProvider {
        simple_vtbl: *const SimpleVtbl,
        fragment_vtbl: *const FragmentVtbl,
        root_vtbl: *const FragmentRootVtbl,
        refcount: AtomicU32,
        hwnd: HWND,
        snapshot: Arc<UiaSnapshot>,
        node_id: u32,
    }

    const SIMPLE_VTBL: SimpleVtbl = SimpleVtbl {
        query_interface: simple_qi,
        add_ref: simple_add_ref,
        release: simple_release,
        get_provider_options,
        get_pattern_provider,
        get_property_value,
        get_host_raw_element_provider,
    };

    const FRAGMENT_VTBL: FragmentVtbl = FragmentVtbl {
        query_interface: frag_qi,
        add_ref: frag_add_ref,
        release: frag_release,
        navigate,
        get_runtime_id,
        get_bounding_rectangle,
        get_embedded_fragment_roots,
        set_focus,
        get_fragment_root,
    };

    const ROOT_VTBL: FragmentRootVtbl = FragmentRootVtbl {
        query_interface: root_qi,
        add_ref: root_add_ref,
        release: root_release,
        element_provider_from_point,
        get_focus,
    };

    fn alloc_provider(hwnd: HWND, snapshot: Arc<UiaSnapshot>, node_id: u32) -> *mut UiaProvider {
        let boxed = Box::new(UiaProvider {
            simple_vtbl: &SIMPLE_VTBL,
            fragment_vtbl: &FRAGMENT_VTBL,
            root_vtbl: &ROOT_VTBL,
            refcount: AtomicU32::new(1),
            hwnd,
            snapshot,
            node_id,
        });
        Box::into_raw(boxed)
    }

    #[inline]
    unsafe fn from_simple(this: *mut c_void) -> *mut UiaProvider {
        this.cast::<UiaProvider>()
    }

    #[inline]
    unsafe fn from_fragment(this: *mut c_void) -> *mut UiaProvider {
        unsafe { this.cast::<u8>().sub(std::mem::size_of::<usize>()).cast::<UiaProvider>() }
    }

    #[inline]
    unsafe fn from_root(this: *mut c_void) -> *mut UiaProvider {
        unsafe {
            this.cast::<u8>()
                .sub(std::mem::size_of::<usize>() * 2)
                .cast::<UiaProvider>()
        }
    }

    unsafe fn qi_impl(
        base: *mut UiaProvider,
        riid: *const Guid,
        ppv: *mut *mut c_void,
    ) -> i32 {
        if ppv.is_null() {
            return E_POINTER;
        }
        unsafe { *ppv = null_mut() };
        if riid.is_null() {
            return E_NOINTERFACE;
        }
        let iid = unsafe { *riid };
        let is_root = unsafe { (*base).node_id == (&(*base).snapshot).root };
        let target: *mut c_void = if iid == IID_IUNKNOWN || iid == IID_IRAW_ELEMENT_PROVIDER_SIMPLE {
            base.cast()
        } else if iid == IID_IRAW_ELEMENT_PROVIDER_FRAGMENT {
            unsafe { base.cast::<u8>().add(std::mem::size_of::<usize>()).cast() }
        } else if is_root && iid == IID_IRAW_ELEMENT_PROVIDER_FRAGMENT_ROOT {
            unsafe { base.cast::<u8>().add(std::mem::size_of::<usize>() * 2).cast() }
        } else {
            return E_NOINTERFACE;
        };
        unsafe {
            (&(*base).refcount).fetch_add(1, Ordering::Relaxed);
            *ppv = target;
        }
        S_OK
    }

    unsafe fn add_ref_impl(base: *mut UiaProvider) -> u32 {
        unsafe { (&(*base).refcount).fetch_add(1, Ordering::Relaxed) + 1 }
    }

    unsafe fn release_impl(base: *mut UiaProvider) -> u32 {
        let prev = unsafe { (&(*base).refcount).fetch_sub(1, Ordering::Release) };
        if prev == 1 {
            std::sync::atomic::fence(Ordering::Acquire);
            unsafe { drop(Box::from_raw(base)) };
            0
        } else {
            prev - 1
        }
    }

    unsafe extern "system" fn simple_qi(t: *mut c_void, r: *const Guid, p: *mut *mut c_void) -> i32 {
        unsafe { qi_impl(from_simple(t), r, p) }
    }
    unsafe extern "system" fn simple_add_ref(t: *mut c_void) -> u32 {
        unsafe { add_ref_impl(from_simple(t)) }
    }
    unsafe extern "system" fn simple_release(t: *mut c_void) -> u32 {
        unsafe { release_impl(from_simple(t)) }
    }
    unsafe extern "system" fn frag_qi(t: *mut c_void, r: *const Guid, p: *mut *mut c_void) -> i32 {
        unsafe { qi_impl(from_fragment(t), r, p) }
    }
    unsafe extern "system" fn frag_add_ref(t: *mut c_void) -> u32 {
        unsafe { add_ref_impl(from_fragment(t)) }
    }
    unsafe extern "system" fn frag_release(t: *mut c_void) -> u32 {
        unsafe { release_impl(from_fragment(t)) }
    }
    unsafe extern "system" fn root_qi(t: *mut c_void, r: *const Guid, p: *mut *mut c_void) -> i32 {
        unsafe { qi_impl(from_root(t), r, p) }
    }
    unsafe extern "system" fn root_add_ref(t: *mut c_void) -> u32 {
        unsafe { add_ref_impl(from_root(t)) }
    }
    unsafe extern "system" fn root_release(t: *mut c_void) -> u32 {
        unsafe { release_impl(from_root(t)) }
    }

    unsafe extern "system" fn get_provider_options(_this: *mut c_void, out: *mut i32) -> i32 {
        if out.is_null() {
            return E_POINTER;
        }
        unsafe { *out = PROVIDER_OPTIONS_SERVER_SIDE };
        S_OK
    }

    unsafe extern "system" fn get_pattern_provider(
        _this: *mut c_void,
        _pattern_id: i32,
        out: *mut *mut c_void,
    ) -> i32 {
        if out.is_null() {
            return E_POINTER;
        }
        unsafe { *out = null_mut() };
        S_OK
    }

    unsafe extern "system" fn get_property_value(
        this: *mut c_void,
        property_id: i32,
        out: *mut Variant,
    ) -> i32 {
        if out.is_null() {
            return E_POINTER;
        }
        unsafe { *out = Variant::empty() };
        let base = unsafe { &*from_simple(this) };
        let Some(node): Option<&UiaNode> = base.snapshot.node(base.node_id) else {
            return S_OK;
        };
        let v = match property_id {
            UIA_CONTROL_TYPE_PROPERTY_ID => Variant::from_i4(node.role.control_type_id()),
            UIA_NAME_PROPERTY_ID => unsafe { Variant::from_str(&node.name) },
            UIA_FULL_DESCRIPTION_PROPERTY_ID => unsafe { Variant::from_str(&node.description) },
            UIA_VALUE_VALUE_PROPERTY_ID => unsafe { Variant::from_str(&node.value) },
            UIA_VALUE_IS_READ_ONLY_PROPERTY_ID => Variant::from_bool(node.readonly),
            UIA_AUTOMATION_ID_PROPERTY_ID => unsafe {
                Variant::from_str(&format!("ferrum-a11y-{}", node.id))
            },
            UIA_HAS_KEYBOARD_FOCUS_PROPERTY_ID => Variant::from_bool(node.focused),
            UIA_IS_KEYBOARD_FOCUSABLE_PROPERTY_ID => Variant::from_bool(node.focusable),
            UIA_IS_ENABLED_PROPERTY_ID => Variant::from_bool(!node.disabled),
            UIA_IS_CONTROL_ELEMENT_PROPERTY_ID | UIA_IS_CONTENT_ELEMENT_PROPERTY_ID => {
                Variant::from_bool(!node.hidden)
            }
            UIA_IS_OFFSCREEN_PROPERTY_ID => {
                let (_, _, w, h) = node.bounds;
                Variant::from_bool(node.hidden || w <= 0.0 || h <= 0.0)
            }
            UIA_IS_REQUIRED_FOR_FORM_PROPERTY_ID => Variant::from_bool(node.required),
            UIA_IS_DIALOG_PROPERTY_ID => Variant::from_bool(node.is_dialog),
            UIA_HEADING_LEVEL_PROPERTY_ID => {
                let lvl = if (1..=6).contains(&node.heading_level) {
                    HEADING_LEVEL_NONE + i32::from(node.heading_level)
                } else {
                    HEADING_LEVEL_NONE
                };
                Variant::from_i4(lvl)
            }
            _ => Variant::empty(),
        };
        unsafe { *out = v };
        S_OK
    }

    unsafe extern "system" fn get_host_raw_element_provider(
        this: *mut c_void,
        out: *mut *mut c_void,
    ) -> i32 {
        if out.is_null() {
            return E_POINTER;
        }
        unsafe { *out = null_mut() };
        let base = unsafe { &*from_simple(this) };
        if base.node_id != base.snapshot.root {
            return S_OK;
        }
        if let Some(fns) = load_uia_core() {
            unsafe { (fns.host_from_hwnd)(base.hwnd, out) }
        } else {
            S_OK
        }
    }

    unsafe extern "system" fn navigate(
        this: *mut c_void,
        direction: i32,
        out: *mut *mut c_void,
    ) -> i32 {
        if out.is_null() {
            return E_POINTER;
        }
        unsafe { *out = null_mut() };
        let base = unsafe { &*from_fragment(this) };
        let Some(node) = base.snapshot.node(base.node_id) else {
            return S_OK;
        };
        let target_id = match direction {
            NAV_PARENT => node.parent,
            NAV_FIRST_CHILD => node.children.first().copied(),
            NAV_LAST_CHILD => node.children.last().copied(),
            NAV_NEXT_SIBLING | NAV_PREV_SIBLING => node.parent.and_then(|pid| {
                let parent = base.snapshot.node(pid)?;
                let idx = parent.children.iter().position(|&c| c == node.id)?;
                if direction == NAV_NEXT_SIBLING {
                    parent.children.get(idx + 1).copied()
                } else {
                    idx.checked_sub(1).and_then(|i| parent.children.get(i).copied())
                }
            }),
            _ => None,
        };
        if let Some(tid) = target_id {
            let p = alloc_provider(base.hwnd, Arc::clone(&base.snapshot), tid);
            unsafe {
                *out = p.cast::<u8>().add(std::mem::size_of::<usize>()).cast();
            }
        }
        S_OK
    }

    unsafe extern "system" fn get_runtime_id(this: *mut c_void, out: *mut *mut c_void) -> i32 {
        if out.is_null() {
            return E_POINTER;
        }
        unsafe { *out = null_mut() };
        let base = unsafe { &*from_fragment(this) };
        // UIA AppendRuntimeId = 42 as first element ensures window-scoped uniqueness.
        let ids: [i32; 2] = [42, base.node_id as i32];
        let sa = unsafe { SafeArrayCreateVector(VT_I4, 0, ids.len() as u32) };
        if sa.is_null() {
            return E_OUTOFMEMORY;
        }
        for (i, mut val) in ids.into_iter().enumerate() {
            let idx = i as i32;
            let _ = unsafe { SafeArrayPutElement(sa, &idx, (&raw mut val).cast()) };
        }
        unsafe { *out = sa };
        S_OK
    }

    unsafe extern "system" fn get_bounding_rectangle(
        this: *mut c_void,
        out: *mut UiaRect,
    ) -> i32 {
        if out.is_null() {
            return E_POINTER;
        }
        let base = unsafe { &*from_fragment(this) };
        let Some(node) = base.snapshot.node(base.node_id) else {
            unsafe {
                *out = UiaRect {
                    left: 0.0,
                    top: 0.0,
                    width: 0.0,
                    height: 0.0,
                };
            }
            return S_OK;
        };
        let (x, y, w, h) = node.bounds;
        let mut pt = Point {
            x: x.round() as i32,
            y: y.round() as i32,
        };
        unsafe {
            let _ = ClientToScreen(base.hwnd, &mut pt);
            *out = UiaRect {
                left: pt.x as f64,
                top: pt.y as f64,
                width: w.max(0.0) as f64,
                height: h.max(0.0) as f64,
            };
        }
        S_OK
    }

    unsafe extern "system" fn get_embedded_fragment_roots(
        _this: *mut c_void,
        out: *mut *mut c_void,
    ) -> i32 {
        if out.is_null() {
            return E_POINTER;
        }
        unsafe { *out = null_mut() };
        S_OK
    }

    unsafe extern "system" fn set_focus(_this: *mut c_void) -> i32 {
        S_OK
    }

    unsafe extern "system" fn get_fragment_root(
        this: *mut c_void,
        out: *mut *mut c_void,
    ) -> i32 {
        if out.is_null() {
            return E_POINTER;
        }
        let base = unsafe { &*from_fragment(this) };
        let p = alloc_provider(base.hwnd, Arc::clone(&base.snapshot), base.snapshot.root);
        unsafe {
            *out = p.cast::<u8>().add(std::mem::size_of::<usize>() * 2).cast();
        }
        S_OK
    }

    unsafe extern "system" fn element_provider_from_point(
        this: *mut c_void,
        screen_x: f64,
        screen_y: f64,
        out: *mut *mut c_void,
    ) -> i32 {
        if out.is_null() {
            return E_POINTER;
        }
        unsafe { *out = null_mut() };
        let base = unsafe { &*from_root(this) };
        let mut origin = Point { x: 0, y: 0 };
        unsafe {
            let _ = ClientToScreen(base.hwnd, &mut origin);
        }
        let cx = (screen_x - origin.x as f64) as f32;
        let cy = (screen_y - origin.y as f64) as f32;
        if let Some(id) = base.snapshot.hit_test(cx, cy) {
            let p = alloc_provider(base.hwnd, Arc::clone(&base.snapshot), id);
            unsafe {
                *out = p.cast::<u8>().add(std::mem::size_of::<usize>()).cast();
            }
        }
        S_OK
    }

    unsafe extern "system" fn get_focus(this: *mut c_void, out: *mut *mut c_void) -> i32 {
        if out.is_null() {
            return E_POINTER;
        }
        unsafe { *out = null_mut() };
        let base = unsafe { &*from_root(this) };
        if let Some(fid) = base.snapshot.focused {
            let p = alloc_provider(base.hwnd, Arc::clone(&base.snapshot), fid);
            unsafe {
                *out = p.cast::<u8>().add(std::mem::size_of::<usize>()).cast();
            }
        }
        S_OK
    }

    /// Handles `WM_GETOBJECT` for `UiaRootObjectId`. Returns `Some(lresult)` when handled.
    pub(crate) fn handle_wm_getobject(
        hwnd: HWND,
        wparam: usize,
        lparam: isize,
        snapshot: Option<Arc<UiaSnapshot>>,
    ) -> Option<isize> {
        if lparam as i32 != UIA_ROOT_OBJECT_ID {
            return None;
        }
        let fns = load_uia_core()?;
        let snap = snapshot?;
        let root_id = snap.root;
        let provider = alloc_provider(hwnd, snap, root_id);
        // `UiaReturnRawElementProvider` takes an AddRef if it retains the pointer;
        // release our creation ref afterward to avoid leaking.
        let lres = unsafe { (fns.return_raw)(hwnd, wparam, lparam, provider.cast()) };
        unsafe {
            let _ = release_impl(provider);
        }
        Some(lres)
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::uia::{UiaNode, UiaRole};

        #[test]
        fn uia_com_abi_sizes_and_query_interface() {
            assert_eq!(std::mem::size_of::<Variant>(), 24);
            assert_eq!(std::mem::size_of::<UiaRect>(), 32);
            assert_eq!(std::mem::size_of::<Guid>(), 16);

            let snap = Arc::new(UiaSnapshot {
                nodes: vec![
                    UiaNode {
                        id: 0,
                        role: UiaRole::Document,
                        name: "Test Doc".into(),
                        description: String::new(),
                        value: String::new(),
                        heading_level: 0,
                        bounds: (0.0, 0.0, 800.0, 600.0),
                        disabled: false,
                        focused: false,
                        focusable: true,
                        required: false,
                        readonly: false,
                        hidden: false,
                        is_dialog: false,
                        parent: None,
                        children: vec![1],
                    },
                    UiaNode {
                        id: 1,
                        role: UiaRole::Button,
                        name: "Submit".into(),
                        description: String::new(),
                        value: String::new(),
                        heading_level: 0,
                        bounds: (10.0, 20.0, 100.0, 32.0),
                        disabled: false,
                        focused: true,
                        focusable: true,
                        required: false,
                        readonly: false,
                        hidden: false,
                        is_dialog: false,
                        parent: Some(0),
                        children: vec![],
                    },
                ],
                root: 0,
                focused: Some(1),
                generation: 1,
            });
            let p = alloc_provider(null_mut(), snap, 0);
            unsafe {
                let mut frag: *mut c_void = null_mut();
                assert_eq!(
                    qi_impl(p, &IID_IRAW_ELEMENT_PROVIDER_FRAGMENT, &mut frag),
                    S_OK
                );
                assert!(!frag.is_null());
                let mut root: *mut c_void = null_mut();
                assert_eq!(
                    qi_impl(p, &IID_IRAW_ELEMENT_PROVIDER_FRAGMENT_ROOT, &mut root),
                    S_OK
                );
                assert!(!root.is_null());
                let mut first: *mut c_void = null_mut();
                assert_eq!(navigate(frag, NAV_FIRST_CHILD, &mut first), S_OK);
                assert!(!first.is_null());
                assert_eq!(frag_release(first), 0);
                assert_eq!(root_release(root), 2);
                assert_eq!(frag_release(frag), 1);
                assert_eq!(release_impl(p), 0);
            }
        }
    }
}
