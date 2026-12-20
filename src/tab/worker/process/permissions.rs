//! Capabilities originate in the browser. The tab cannot grant itself a
//! local navigation, clipboard read or a different origin for the lock icon.
use super::*;
use ferrum_net::broker::Network;

#[derive(Default)]
pub(super) struct Permissions {
    active: bool,
    pub version: u64,
    address: Option<Url>,
    read: Option<Instant>,
    write: Option<Instant>,
    activation: Option<Instant>,
    right_pressed: bool,
    menu_release: Option<(u64, u64, f32, f32, Instant)>,
    fullscreen: bool,
    sandbox: Option<ferrum_js::PopupSandbox>,
    viewports: VecDeque<(u32, u32)>,
}
impl Permissions {
    pub fn with_sandbox(sandbox: Option<ferrum_js::PopupSandbox>) -> Self {
        Self {
            sandbox,
            ..Self::default()
        }
    }
}
fn fresh(t: Option<Instant>) -> bool {
    t.is_some_and(|v| v.elapsed() < Duration::from_secs(5))
}
pub(super) fn same_page(a: &Url, b: &Url) -> bool {
    if matches!(a.scheme.as_str(), "http" | "https") {
        return a.same_origin(b);
    }
    let mut url = a.clone();
    url.fragment = b.fragment.clone();
    url == *b
}
fn content_target(from: &Url, to: &Url) -> bool {
    match to.scheme.as_str() {
        "http" | "https" => true,
        "about" => {
            to.opaque.as_deref() == Some("blank")
                || (from.scheme == "about"
                    && !from
                        .opaque
                        .as_deref()
                        .is_some_and(|v| v.eq_ignore_ascii_case("blank")))
        }
        "file" => from.scheme == "file",
        _ => false,
    }
}
impl Permissions {
    pub fn retain_document(&self, req: &HttpRequest, push: bool) -> bool {
        retains_document(self.address.as_ref(), req, push)
    }

    fn clear_gestures(&mut self) {
        self.read = None;
        self.write = None;
        self.activation = None;
        self.right_pressed = false;
        self.menu_release = None;
        self.fullscreen = false;
    }
    pub fn observe(&mut self, work: &Work) {
        if self.version != work.version {
            self.right_pressed = false;
            self.menu_release = None;
        }
        self.version = work.version;
        self.active = work.view.visible && work.view.focused;
        if !self.active {
            self.read = None;
            self.write = None;
            self.activation = None;
            self.right_pressed = false;
            self.menu_release = None;
        }
        let size = (work.view.w, work.view.h);
        if self.viewports.back() != Some(&size) {
            self.viewports.push_back(size);
            if self.viewports.len() > 64 {
                self.viewports.pop_front();
            }
        }
        for input in &work.input {
            // A reply is meaningful only for an observed press and release
            // in this focused document. This is not a user activation grant.
            match input {
                Input::Task(Command::MouseDown(vp, MouseButton::Right, x, y, _)) => {
                    self.right_pressed = self.active && vp.contains(*x, *y);
                    self.menu_release = None;
                }
                Input::Task(Command::MouseUp(vp, MouseButton::Right, x, y, _, Some(serial))) => {
                    self.menu_release = (self.active && self.right_pressed && vp.contains(*x, *y))
                        .then(|| (*serial, work.serial, *x, *y, Instant::now()));
                    self.right_pressed = false;
                }
                Input::Move(_, x, y, _) => {
                    if self.menu_release.is_some_and(|(_, _, px, py, _)| (*x, *y) != (px, py)) {
                        self.menu_release = None;
                    }
                }
                _ => {
                    self.right_pressed = false;
                    self.menu_release = None;
                }
            }
            if let Input::Leave = input {
                self.fullscreen = false;
                self.activation = None;
            }
            let Input::Task(command) = input else {
                continue;
            };
            match command {
                Command::Navigate(..) | Command::Back | Command::Forward | Command::Stop => {
                    self.clear_gestures()
                }
                Command::Copy if self.active => self.write = Some(Instant::now()),
                Command::KeyDown(key, _, _, mods, _) if self.active => {
                    if mods.ctrl && !mods.alt {
                        match key {
                            Key::Char('v') => self.read = Some(Instant::now()),
                            Key::Char('c' | 'x') => self.write = Some(Instant::now()),
                            _ => {}
                        }
                    } else if !mods.ctrl && !mods.alt && *key != Key::Escape {
                        self.activation = Some(Instant::now());
                    }
                }
                Command::MouseDown(_, MouseButton::Left, ..) if self.active => {
                    self.activation = Some(Instant::now())
                }
                _ => {}
            }
        }
    }
    pub fn accepts_size(&self, width: u32, height: u32) -> bool {
        self.viewports.contains(&(width, height))
    }
    pub fn from_page(&self, begin: Begin, net: &Network, current: &Url) -> Option<Navigation> {
        let r = begin.request;
        let principal = net.top();
        let to = &r.url;
        if !same_page(current, &principal)
            || !r.is_top_level_nav
            || r.resource.is_some()
            || r.embedding.is_some()
            || !(content_target(current, to) || current == to)
            || r.initiator_url
                .as_ref()
                .is_some_and(|from| !same_page(from, current))
        {
            return None;
        }
        // Reconstruct the only two top-level request shapes supported by
        // this engine. A renderer cannot invent request or profile metadata.
        let cache_mode = r.cache_mode;
        let bypass_cache = r.bypass_cache;
        let referrer_policy = r.referrer_policy;
        let mut request = match r.method.as_str() {
            "GET" if r.headers.is_empty() && r.body.is_none() => HttpRequest::get(r.url),
            "POST" if matches!(to.scheme.as_str(), "http" | "https") && net.permits_form(to) => {
                let [(k, v)] = r.headers.as_slice() else {
                    return None;
                };
                let mime = v.split(';').next()?.trim().to_ascii_lowercase();
                if !k.eq_ignore_ascii_case("Content-Type")
                    || v.len() > 256
                    || v.contains(['\r', '\n', '\0'])
                    || !matches!(
                        mime.as_str(),
                        "application/x-www-form-urlencoded" | "text/plain" | "multipart/form-data"
                    )
                {
                    return None;
                }
                HttpRequest::post(r.url, v, r.body?)
            }
            _ => return None,
        };
        if matches!(current.scheme.as_str(), "http" | "https") {
            request.initiator_url = Some(current.clone());
        }
        request.cache_mode = cache_mode;
        request.bypass_cache = bypass_cache;
        request.referrer_policy = referrer_policy;
        Some(Navigation {
            request,
            push: begin.push,
            traversal: None,
            version: self.version,
        })
    }
    pub fn clipboard(&mut self, text: Option<String>) -> Option<String> {
        if !self.active {
            return None;
        }
        const MAX: usize = 4 * 1024 * 1024;
        match text {
            Some(s) if fresh(self.write.take()) && s.len() <= MAX => {
                Clipboard::set_text(&s).then(String::new)
            }
            None if fresh(self.read.take()) => Clipboard::get_text().filter(|s| s.len() <= MAX),
            _ => None,
        }
    }
    pub fn validate(&mut self, update: &mut Update, net: &Network, requested: &Url) -> bool {
        let url = net.top();
        if let Some(s) = &mut update.status {
            // A redirect might commit before a previous loading frame is
            // delivered. Discard such a frame without changing the address.
            if !same_page(&s.url, &url) {
                return false;
            }
            let transport = net.transport();
            if s.url != *requested
                || s.version.is_some()
                || s.tls.is_some()
                || transport.from_cache
            {
                s.tls = transport.tls;
                s.version = transport.version;
                s.from_cache = transport.from_cache;
            } else {
                s.tls = None;
                s.version = None;
                s.from_cache = false;
            }
            s.has_csp |= transport.csp;
            if s.top_layer.is_none() {
                self.fullscreen = false;
            }
            if s.top_layer.is_some() && !self.fullscreen {
                self.fullscreen = self.active && fresh(self.activation.take());
                if !self.fullscreen {
                    s.top_layer = None;
                }
            }
        }
        if let Some(status) = &update.status {
            self.address = Some(status.url.clone());
        }
        if let Some(reply) = &mut update.context {
            if !self.active || !self.menu_release.take().is_some_and(|(id, sent, _, _, at)| {
                id == reply.serial && update.ack >= sent && fresh(Some(at))
            }) {
                update.context = None;
            } else if reply.link.as_ref().is_some_and(|link| {
                link.len() > 64 * 1024 || link.contains(['\r', '\n', '\0'])
                    || !Url::parse(link).is_ok_and(|target| content_target(&url, &target))
            }) {
                reply.link = None;
            }
        }
        let sanitize_initiator = |initiator: &mut Option<Url>| {
            if matches!(url.scheme.as_str(), "http" | "https") {
                if !initiator.as_ref().is_some_and(|from| same_page(from, &url)) {
                    *initiator = Some(url.clone());
                }
            } else {
                *initiator = None;
            }
        };
        let broker_sandbox = self.sandbox;
        update.opened.retain_mut(|(req, _)| {
            if !content_target(&url, &req.url) {
                return false;
            }
            if let Some(sb) = broker_sandbox {
                if !sb.allow_popups {
                    return false;
                }
                if let Some(inherited) = sb.inherited_for_popup() {
                    req.sandbox = Some(
                        req.sandbox
                            .map_or(inherited, |inner| inherited.intersect(inner)),
                    );
                }
            }
            if req.window_name.as_ref().is_some_and(|n| n.len() > 4096) {
                req.window_name = None;
            }
            sanitize_initiator(&mut req.initiator_url);
            true
        });
        update.opened.truncate(8);
        let broker_origin = if matches!(url.scheme.as_str(), "http" | "https") {
            url.web_origin()
        } else {
            String::from("null")
        };
        update.popup_ops.retain_mut(|op| match op {
            ferrum_js::PopupOp::Navigate(_, target, _, initiator, _) => {
                if !content_target(&url, target) {
                    return false;
                }
                sanitize_initiator(initiator);
                true
            }
            ferrum_js::PopupOp::Close(_) | ferrum_js::PopupOp::Focus(_) => true,
            ferrum_js::PopupOp::PostMessage(_, payload, source_origin, target_origin)
            | ferrum_js::PopupOp::ReplyMessage(_, _, _, payload, source_origin, target_origin) => {
                if payload.len() > ferrum_js::MAX_POPUP_MESSAGE_BYTES.saturating_mul(2)
                    || target_origin.len() > 2048
                {
                    return false;
                }
                *source_origin = broker_origin.clone();
                true
            }
        });
        update.popup_ops.truncate(32);
        true
    }
}

#[test]
fn context_reply_needs_one_current_active_press_and_release() {
    let url = Url::parse("https://example.test/").unwrap();
    let network = Network::new(HttpClient::new(), 1, 1, url.clone(), None);
    let vp = Rect { x: 0., y: 60., width: 800., height: 500. };
    let down = || Input::Task(Command::MouseDown(vp, MouseButton::Right, 20., 85., Modifiers::default()));
    let up = || Input::Task(Command::MouseUp(vp, MouseButton::Right, 20., 85., Modifiers::default(), Some(7)));
    let work = |input: VecDeque<Input>, focused| Work {
        input, version: 1, serial: 3, force_full_paint: false,
        video_gaps: Vec::new(),
        view: View { w: 800, h: 500, dark: false, reduced_motion: false, preserve_net_log: false, lang: crate::i18n::Language::En, caret: false, visible: true, focused, panel: None, gpu_video: false },
    };
    let accepts = |gate: &mut Permissions, serial, ack| {
        let out = Output {
            ack,
            context: Some(ContextReply { serial, allowed: true, link: None, node: Some(1) }),
            ..Default::default()
        };
        let (mut packet, _) = Update::from_output(out, None, (0, 0), None, None, 0);
        assert!(gate.validate(&mut packet, &network, &url));
        packet.context.is_some()
    };
    let mut gate = Permissions::default();
    gate.observe(&work(VecDeque::new(), true));
    assert!(!accepts(&mut gate, 7, 3));
    gate.observe(&work([up()].into(), true));
    assert!(!accepts(&mut gate, 7, 3));
    gate.observe(&work([down(), up()].into(), false));
    assert!(!accepts(&mut gate, 7, 3));
    gate.observe(&work([down(), up()].into(), true));
    assert!(!accepts(&mut gate, 9, 3));
    gate.observe(&work([down(), up()].into(), true));
    assert!(!accepts(&mut gate, 7, 2));
    gate.observe(&work([down(), up(), Input::Scroll(12.)].into(), true));
    assert!(!accepts(&mut gate, 7, 3));
    gate.observe(&work([down(), up(), Input::Move(vp, 42., 80., Modifiers::default())].into(), true));
    assert!(!accepts(&mut gate, 7, 3));
    gate.observe(&work([down()].into(), true));
    gate.observe(&work([up()].into(), true));
    assert!(gate.activation.is_none() && gate.read.is_none() && gate.write.is_none());
    assert!(accepts(&mut gate, 7, 3));
    assert!(!accepts(&mut gate, 7, 3), "the reply is single-use");
}
