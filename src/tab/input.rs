//! Keyboard defaults run after the page has had a chance to cancel them.
use super::*;

fn dom_key(key: Key, shift: bool) -> String {
    match key {
        Key::Char(ch) if shift => ch.to_uppercase().collect(),
        Key::Char(ch) => ch.to_string(),
        Key::Space => " ".into(),
        Key::Down => "ArrowDown".into(),
        Key::Up => "ArrowUp".into(),
        Key::Left => "ArrowLeft".into(),
        Key::Right => "ArrowRight".into(),
        Key::Plus => if shift { "+" } else { "=" }.into(),
        Key::Minus => if shift { "_" } else { "-" }.into(),
        Key::Unknown(k) => match k {
            16 => "Shift",
            17 => "Control",
            18 => "Alt",
            20 => "CapsLock",
            _ => "Unidentified",
        }
        .into(),
        _ => format!("{key:?}"),
    }
}

fn event(js: &mut JsRuntime, id: NodeId, kind: &str, bubbles: bool) {
    dispatch_dom_event(
        js,
        Some(id),
        DomEventInit {
            event_type: kind.into(),
            bubbles,
            ..Default::default()
        },
    );
}
pub(super) fn move_focus(js: &mut JsRuntime, next: Option<NodeId>, edited: &mut Option<NodeId>) {
    if js.focused_node == next {
        return;
    }
    let prev = js.focused_node.take();
    js.focus_changed = true;
    if let Some(old) = prev {
        if edited.take() == Some(old) {
            event(js, old, "change", true);
        }
        event(js, old, "blur", false);
        event(js, old, "focusout", true);
    }
    // An onblur handler may have moved focus itself.
    if js.focused_node.is_none()
        && let Some(id) = next
    {
        js.focused_node = Some(id);
        event(js, id, "focus", false);
        if js.focused_node == Some(id) {
            event(js, id, "focusin", true);
        }
    }
}

fn next_position(s:&str,pos:usize,right:bool,word:bool)->usize {
    use ferrum_net::unicode::breaks::*;
    if word{
        word_position(s,pos,right)
    }else if right{
        next_grapheme(s,pos)
    }else{
        previous_grapheme(s,pos)
    }
}
fn line_position(value: &str, caret: usize, key: Key, ctrl: bool) -> usize {
    let start = value[..caret].rfind('\n').map_or(0, |i| i + 1);
    let end = value[caret..].find('\n').map_or(value.len(), |i| caret + i);
    let col=ferrum_net::unicode::breaks::grapheme_boundaries(&value[start..caret]).count()-1;
    let across=|a:usize,b:usize| {
        ferrum_net::unicode::breaks::grapheme_boundaries(&value[a..b]).nth(col).map_or(b,|i|a+i)
    };
    match key {
        Key::Home => {
            if ctrl {
                0
            } else {
                start
            }
        }
        Key::End => {
            if ctrl {
                value.len()
            } else {
                end
            }
        }
        Key::Up if start > 0 => across(
            value[..start - 1].rfind('\n').map_or(0, |i| i + 1),
            start - 1,
        ),
        Key::Down if end < value.len() => across(
            end + 1,
            value[end + 1..]
                .find('\n')
                .map_or(value.len(), |i| end + 1 + i),
        ),
        Key::Up => 0,
        _ => value.len(),
    }
}
impl Tab {
    fn sync_input(&mut self) {
        if let Some(js) = &mut self.js {
            if js.focus_changed {
                self.interaction.focused = js.focused_node_in_main_doc();
                js.focus_changed = false;
                self.needs_style_and_layout = true;
                self.needs_repaint = true;
            }
            if js.dom_mutated {
                // Tab::tick consumes this flag after updating the title.
                self.needs_style_and_layout = true;
                self.needs_repaint = true;
            }
        }
    }

    fn keyboard_event(
        &mut self,
        kind: &str,
        key: Key,
        code: &str,
        key_code: u32,
        mods: Modifiers,
        repeat: bool,
    ) -> bool {
        let Some(js) = &mut self.js else {
            return false;
        };
        let target = self
            .interaction
            .focused
            .or_else(|| js.doc.body())
            .unwrap_or_else(|| js.doc.root());
        let cancelled = dispatch_dom_event(
            js,
            Some(target),
            DomEventInit {
                event_type: kind.into(),
                key: dom_key(key, mods.shift),
                code: code.into(),
                key_code,
                ctrl_key: mods.ctrl,
                shift_key: mods.shift,
                alt_key: mods.alt,
                repeat,
                bubbles: true,
                cancelable: true,
                ..Default::default()
            },
        );
        self.sync_input();
        cancelled
    }

    pub fn handle_key_up(&mut self, key: Key, code: &str, key_code: u32, mods: Modifiers) {
        if let Some(w) = &self.worker {
            let code=code.to_owned();
            w.post(Command::KeyUp(key,code,key_code,mods));
            return;
        }
        if let Some(child) = self.frames.keyboard_target() {
            self.needs_repaint = true;
            return child.with_parent(&mut self.js, |frame| frame.handle_key_up(key, code, key_code, mods));
        }
        if let Some(realm) = self.frames.mirror_keyboard_realm() {
            self.mirror_key_up(realm, key, code, key_code, mods);
            return;
        }
        self.suppress_char = false;
        self.keyboard_event("keyup", key, code, key_code, mods, false);
    }

    fn edit(&mut self, id: NodeId, kind: &str, insert: &str, word: bool) -> bool {
        let Some(js) = &mut self.js else {
            return false;
        };
        let Some(el) = js.doc.as_element(id).filter(|el| el.can_edit()) else {
            return false;
        };
        let text = el.prepare_input(insert);
        if !insert.is_empty() && text.is_empty() {
            return true;
        }
        let data = if kind.starts_with("delete") || kind == "insertLineBreak" {
            None
        } else {
            Some(text.clone())
        };
        let cancelled = dispatch_dom_event(
            js,
            Some(id),
            DomEventInit {
                event_type: "beforeinput".into(),
                input_type: kind.into(),
                data: data.clone(),
                bubbles: true,
                cancelable: true,
                ..Default::default()
            },
        );
        if cancelled || js.focused_node != Some(id) {
            self.sync_input();
            return true;
        }
        let Some(el) = js.doc.as_element_mut(id).filter(|el| el.can_edit()) else {
            return true;
        };
        let mut range = el.selection_range();
        if range.is_empty() && kind.starts_with("delete") {
            if kind.ends_with("Backward") {
                range.start = next_position(&el.input_value, range.start, false, word);
            }
            if kind.ends_with("Forward") {
                range.end = next_position(&el.input_value, range.end, true, word);
            }
        }
        if range.is_empty() && text.is_empty() {
            return true;
        }
        let was_empty = el.input_value.is_empty();
        el.replace_range(range, &text);
        if was_empty != el.input_value.is_empty() && el.get_attr("placeholder").is_some() {
            // Value changes are not attribute mutations. Invalidate the
            // snapshot before a synchronous read in an input listener.
            js.view.invalidate();
            self.needs_style_and_layout = true;
        }
        el.user_edited = true;
        self.edited_field = Some(id);
        dispatch_dom_event(
            js,
            Some(id),
            DomEventInit {
                event_type: "input".into(),
                input_type: kind.into(),
                data,
                bubbles: true,
                ..Default::default()
            },
        );
        self.sync_input();
        self.needs_repaint = true;
        true
    }

    pub fn handle_char_input(&mut self, ch: char) -> bool {
        if let Some(w) = &self.worker {
            w.post(Command::Char(ch));
            return true;
        }
        if let Some(child) = self.frames.keyboard_target() {
            self.needs_repaint = true;
            return child.with_parent(&mut self.js, |frame| frame.handle_char_input(ch));
        }
        if let Some(realm) = self.frames.mirror_keyboard_realm() {
            return self.mirror_char_input(realm, ch);
        }
        if std::mem::take(&mut self.suppress_char) || ch.is_control() {
            return false;
        }
        let Some(id) = self.interaction.focused else {
            return false;
        };
        self.edit(id, "insertText", ch.encode_utf8(&mut [0; 4]), false)
    }

    fn focus_next(&mut self, backward: bool) -> bool {
        let Some(js) = &mut self.js else {
            return false;
        };
        let mut order = Vec::new();
        for id in js.doc.descendants(js.doc.root()) {
            let Some(el) = js.doc.as_element(id) else {
                continue;
            };
            if el.disabled
                || el.get_attr("hidden").is_some()
                || el
                    .get_attr("type")
                    .is_some_and(|t| t.eq_ignore_ascii_case("hidden"))
                || self.styles.get(&id).is_some_and(|s| s.visibility_hidden)
                || self
                    .layout
                    .as_ref()
                    .is_some_and(|l| !l.node_bounds.contains_key(&id))
            {
                continue;
            }
            let index = el.get_attr("tabindex").and_then(|s| s.parse::<i32>().ok());
            let focusable = matches!(
                el.tag_name.as_str(),
                "input" | "textarea" | "button" | "select" | "summary"
            ) || (el.tag_name == "a" && el.get_attr("href").is_some());
            if index.is_some_and(|i| i < 0) || (!focusable && index.is_none()) {
                continue;
            }
            order.push((index.filter(|&i| i > 0).unwrap_or(i32::MAX), id));
        }
        order.sort_by_key(|item| item.0);
        if backward {
            order.reverse();
        }
        if order.is_empty() {
            return false;
        }
        let i = order
            .iter()
            .position(|(_, id)| Some(*id) == self.interaction.focused)
            .map_or(0, |i| (i + 1) % order.len());
        let id = order[i].1;
        move_focus(js, Some(id), &mut self.edited_field);
        self.sync_input();
        if let Some(bounds) = self.layout.as_ref().and_then(|l| l.node_bounds.get(&id)) {
            let y = bounds.y * self.zoom;
            let bottom = (bounds.y + bounds.height) * self.zoom;
            if y < self.scroll_y {
                self.scroll_y = (y - 16.).max(0.);
            } else if bottom > self.scroll_y + self.viewport_h {
                self.scroll_y = bottom - self.viewport_h + 16.;
            }
            self.clamp_scroll();
        }
        true
    }

    pub fn handle_key_down(
        &mut self,
        key: Key,
        code: &str,
        key_code: u32,
        mods: Modifiers,
        repeat: bool,
        storage: &mut BrowserStorage,
    ) -> bool {
        if let Some(w) = &self.worker {
            let code=code.to_owned();
            w.post(Command::KeyDown(key,code,key_code,mods,repeat));
            return true;
        }
        if let Some(child) = self.frames.keyboard_target() {
            self.needs_repaint = true;
            return child.with_parent(&mut self.js, |frame| frame.handle_key_down(key, code, key_code, mods, repeat, storage));
        }
        if let Some(realm) = self.frames.mirror_keyboard_realm() {
            return self.mirror_key_down(realm, key, code, key_code, mods, repeat);
        }
        self.suppress_char = false;
        if !mods.ctrl && !mods.alt && key != Key::Escape && let Some(js)=&mut self.js {js.note_user_input();}
        if self.keyboard_event("keydown", key, code, key_code, mods, repeat) {
            self.suppress_char = matches!(
                key,
                Key::Char(_) | Key::Space | Key::Plus | Key::Minus | Key::Unknown(_)
            );
            return true;
        }
        self.sync_select_popup();
        if self.select_popup.is_some() {
            match key {
                Key::Escape => {
                    self.select_popup = None;
                    self.bump_paint_epoch();
                    self.needs_repaint = true;
                    return true;
                }
                Key::Down | Key::Up | Key::PageDown | Key::PageUp => {
                    let vis = self.select_popup_visible_count();
                    let page = (vis as isize).max(1);
                    let delta = match key {
                        Key::Down => 1,
                        Key::Up => -1,
                        Key::PageDown => page,
                        _ => -page,
                    };
                    if let Some(popup) = &mut self.select_popup
                        && popup.move_highlight(delta, vis)
                    {
                        self.bump_paint_epoch();
                        self.needs_repaint = true;
                    }
                    return true;
                }
                Key::Home | Key::End => {
                    let vis = self.select_popup_visible_count();
                    if let Some(popup) = &mut self.select_popup
                        && popup.highlight_edge(key == Key::End, vis)
                    {
                        self.bump_paint_epoch();
                        self.needs_repaint = true;
                    }
                    return true;
                }
                Key::Enter | Key::Space => {
                    if let Some(popup) = self.select_popup.take() {
                        if let Some(opt_id) = popup.highlighted_option() {
                            self.commit_select_option(popup.select_node, opt_id);
                        } else {
                            self.bump_paint_epoch();
                            self.needs_repaint = true;
                        }
                    }
                    self.suppress_char = key == Key::Space;
                    return true;
                }
                Key::Tab => {
                    self.select_popup = None;
                    self.bump_paint_epoch();
                    self.needs_repaint = true;
                }
                _ => {}
            }
        }
        if !mods.ctrl && !mods.alt && self.js.as_mut().is_some_and(|js|js.media_key(code)) {
            self.suppress_char=matches!(key,Key::Char(_)|Key::Space);
            self.needs_repaint=true;
            return true;
        }
        if mods.ctrl && !mods.alt && key == Key::Char('c') && !self.selected_text.is_empty() {
            self.copy_selected_text();
            return true;
        }
        if key == Key::Tab && !mods.ctrl && !mods.alt {
            return self.focus_next(mods.shift);
        }
        if matches!(key, Key::Enter | Key::Space) && !mods.ctrl && !mods.alt && !repeat
            && let Some(id) = self.interaction.focused
            && self.request_preferences(id)
        {
            self.suppress_char = key == Key::Space;
            return true;
        }
        if let Some(id) = self.interaction.focused
            && let Some(js) = &mut self.js
            && !ferrum_js::forms::disabled(&js.doc, id)
            && let Some(el) = js.doc.as_element_mut(id)
        {
            if key == Key::Escape {
                move_focus(js, None, &mut self.edited_field);
                self.sync_input();
                return true;
            }
            if el.is_text_control() {
                let (anchor, caret) = el.selection_ends();
                let range = el.selection_range();
                if mods.ctrl && !mods.alt {
                    match key {
                        Key::Char('a') => {
                            el.selection = Some((0, el.input_value.len()));
                            self.needs_repaint = true;
                            return true;
                        }
                        Key::Char('c' | 'x') => {
                            if el
                                .get_attr("type")
                                .is_some_and(|v| v.eq_ignore_ascii_case("password"))
                                || range.is_empty()
                            {
                                return true;
                            }
                            if set_clipboard(&self.http,&el.input_value[range]) && key == Key::Char('x')
                            {
                                self.edit(id, "deleteByCut", "", false);
                            }
                            return true;
                        }
                        Key::Char('v') => {
                            if el.can_edit()
                                && let Some(text) = get_clipboard(&self.http)
                            {
                                self.edit(id, "insertFromPaste", &text, false);
                            }
                            return true;
                        }
                        _ => {}
                    }
                }
                if !mods.alt {
                    match key {
                        Key::Left | Key::Right | Key::Home | Key::End | Key::Up | Key::Down => {
                            let to = match key {
                                Key::Left | Key::Right if !mods.shift && !range.is_empty() => {
                                    if key == Key::Left {
                                        range.start
                                    } else {
                                        range.end
                                    }
                                }
                                Key::Left | Key::Right => next_position(
                                    &el.input_value,
                                    caret,
                                    key == Key::Right,
                                    mods.ctrl,
                                ),
                                Key::Up | Key::Down if el.get_attr("role") == Some("combobox") => {
                                    return true;
                                }
                                _ => line_position(&el.input_value, caret, key, mods.ctrl),
                            };
                            el.selection = Some((if mods.shift { anchor } else { to }, to));
                            self.needs_repaint = true;
                            return true;
                        }
                        Key::Backspace | Key::Delete => {
                            let kind = match (mods.ctrl, key == Key::Backspace) {
                                (true, true) => "deleteWordBackward",
                                (true, false) => "deleteWordForward",
                                (false, true) => "deleteContentBackward",
                                (false, false) => "deleteContentForward",
                            };
                            self.edit(id, kind, "", mods.ctrl);
                            return true;
                        }
                        Key::Enter => {
                            let multiline = el.tag_name == "textarea";
                            let search = el.get_attr("role") == Some("combobox");
                            let form = ferrum_js::forms::owner(&js.doc, id);
                            if multiline && (mods.shift || !search || form.is_none()) {
                                self.edit(id, "insertLineBreak", "\n", false);
                            } else if let Some(form) = form
                                && js.pending_navigation.is_none()
                            {
                                if self.edited_field.take() == Some(id) {
                                    event(js, id, "change", true);
                                }
                                if js.pending_form.is_none() {
                                    ferrum_js::forms::implicit_submit(js, form);
                                }
                                if let Some(req) = js.pending_form.take() {
                                    self.send_request(req, true, storage);
                                } else {
                                    self.sync_input();
                                }
                            }
                            return true;
                        }
                        Key::Space => return true,
                        _ => {}
                    }
                }
            } else if el.is_range_control()
                && !mods.ctrl
                && !mods.alt
                && matches!(
                    key,
                    Key::Left
                        | Key::Right
                        | Key::Up
                        | Key::Down
                        | Key::Home
                        | Key::End
                        | Key::PageUp
                        | Key::PageDown
                )
            {
                let spec = el.range_spec();
                let cur = el.range_value();
                let old_str = el.range_value_string();
                let rtl = self.styles.get(&id).is_some_and(|s| s.direction_rtl);
                let next_val = match key {
                    Key::Home => spec.min,
                    Key::End => spec.max,
                    Key::Left => spec.step_by(cur, if rtl { spec.step_delta() } else { -spec.step_delta() }),
                    Key::Right => spec.step_by(cur, if rtl { -spec.step_delta() } else { spec.step_delta() }),
                    Key::Down => spec.step_by(cur, -spec.step_delta()),
                    Key::Up => spec.step_by(cur, spec.step_delta()),
                    Key::PageDown => spec.step_by(cur, -spec.page_delta()),
                    Key::PageUp => spec.step_by(cur, spec.page_delta()),
                    _ => cur,
                };
                let new_str = spec.format(next_val);
                if new_str != old_str {
                    el.assign_value(new_str);
                    ferrum_js::forms::changed(js, id);
                    self.sync_input();
                    self.bump_paint_epoch();
                    self.needs_repaint = true;
                }
                return true;
            } else if el.tag_name == "select"
                && !mods.ctrl
                && (matches!(key, Key::Space | Key::Enter) || (mods.alt && key == Key::Down))
            {
                self.open_select_popup(id);
                self.suppress_char = key == Key::Space;
                return true;
            } else if el.tag_name == "select"
                && matches!(key, Key::Down | Key::Up | Key::Home | Key::End)
            {
                let is_hidden = |node: NodeId| {
                    self.styles.get(&node).map_or_else(
                        || js.doc.as_element(node).is_some_and(|e| e.get_attr("hidden").is_some()),
                        |st| st.display == ferrum_css::Display::None,
                    )
                };
                let all_opts = ferrum_js::forms::options(&js.doc, id);
                let is_eligible = |n: NodeId| {
                    !ferrum_js::forms::disabled(&js.doc, n)
                        && !is_hidden(n)
                        && !js.doc.ancestors(n).into_iter().take_while(|&a| a != id).any(|a| {
                            js.doc
                                .as_element(a)
                                .is_some_and(|e| e.tag_name == "optgroup")
                                && is_hidden(a)
                        })
                };
                let current = ferrum_js::forms::selected(&js.doc, id);
                let cur_pos = all_opts.iter().position(|n| current.contains(n));
                let choice = match key {
                    Key::Home => all_opts.iter().copied().find(|&n| is_eligible(n)),
                    Key::End => all_opts.iter().rev().copied().find(|&n| is_eligible(n)),
                    Key::Up => match cur_pos {
                        Some(pos) => all_opts[..pos].iter().rev().copied().find(|&n| is_eligible(n)),
                        None => all_opts.iter().copied().find(|&n| is_eligible(n)),
                    },
                    _ => match cur_pos {
                        Some(pos) => all_opts[pos + 1..].iter().copied().find(|&n| is_eligible(n)),
                        None => all_opts.iter().copied().find(|&n| is_eligible(n)),
                    },
                };
                if let Some(choice) = choice
                    && !current.contains(&choice)
                {
                    ferrum_js::forms::select_option(&mut js.doc, id, Some(choice));
                    ferrum_js::forms::changed(js, id);
                    self.sync_input();
                    self.bump_paint_epoch();
                    self.needs_repaint = true;
                }
                return true;
            } else if matches!(key, Key::Enter | Key::Space) && !mods.alt && !mods.ctrl {
                let trigger = matches!(el.tag_name.as_str(), "button" | "input" | "summary")
                    || (el.tag_name == "a" && key == Key::Enter);
                if trigger {
                    let node = ferrum_js::wrap_dom_node(js, id);
                    if let Ok(ferrum_js::JsVal::Object(cb)) = js.get_prop(&node, "click") {
                        let _ = js.call_function(cb, node, &[]);
                    }
                    self.sync_input();
                    return true;
                }
            }
        }
        if mods.ctrl || mods.alt {
            return false;
        }
        let delta = match key {
            Key::Down => 56.,
            Key::Up => -56.,
            Key::PageDown => self.viewport_h * 0.85,
            Key::PageUp => -self.viewport_h * 0.85,
            Key::Space => (if mods.shift { -1. } else { 1. }) * self.viewport_h * 0.85,
            Key::Home => -1.0e8,
            Key::End => 1.0e8,
            _ => return false,
        };
        let vp = Rect {
            x: 0.,
            y: 0.,
            width: self.viewport_w,
            height: self.viewport_h,
        };
        self.scroll_at_without_wheel(vp, self.viewport_w / 2., self.viewport_h / 2., 0., delta);
        true
    }

    fn mirror_key_target(js: &JsRuntime, realm: u16) -> Option<NodeId> {
        let doc_root = js.realm_doc_root(realm)?;
        if let Some(fid) = js.focused_node
            && js.doc.composed_root(fid) == doc_root
        {
            return Some(fid);
        }
        js.doc
            .child_ids(doc_root)
            .find(|&id| js.doc.as_element(id).is_some())
            .and_then(|html| {
                js.doc
                    .child_ids(html)
                    .find(|&id| js.doc.as_element(id).is_some_and(|e| e.tag_name == "body"))
            })
            .or(Some(doc_root))
    }

    fn mirror_focused_node(js: &JsRuntime, realm: u16) -> Option<NodeId> {
        let doc_root = js.realm_doc_root(realm)?;
        let fid = js.focused_node?;
        (js.doc.composed_root(fid) == doc_root).then_some(fid)
    }

    fn mirror_keyboard_event(
        &mut self,
        realm: u16,
        kind: &str,
        key: Key,
        code: &str,
        key_code: u32,
        mods: Modifiers,
        repeat: bool,
    ) -> bool {
        let Some(js) = &mut self.js else {
            return false;
        };
        let Some(prev) = js.enter_active_realm(realm) else {
            return false;
        };
        let cancelled = if let Some(target) = Self::mirror_key_target(js, realm) {
            dispatch_dom_event(
                js,
                Some(target),
                DomEventInit {
                    event_type: kind.into(),
                    key: dom_key(key, mods.shift),
                    code: code.into(),
                    key_code,
                    ctrl_key: mods.ctrl,
                    shift_key: mods.shift,
                    alt_key: mods.alt,
                    repeat,
                    bubbles: true,
                    cancelable: true,
                    ..Default::default()
                },
            )
        } else {
            false
        };
        js.doc.mark_dirty();
        js.leave_realm(prev);
        self.needs_repaint = true;
        cancelled
    }

    fn mirror_edit(
        &mut self,
        realm: u16,
        id: NodeId,
        kind: &str,
        insert: &str,
        word: bool,
    ) -> bool {
        let Some(js) = &mut self.js else {
            return false;
        };
        let Some(prev) = js.enter_active_realm(realm) else {
            return false;
        };
        let handled = (|| {
            let Some(el) = js.doc.as_element(id).filter(|el| el.can_edit()) else {
                return false;
            };
            let text = el.prepare_input(insert);
            if !insert.is_empty() && text.is_empty() {
                return true;
            }
            let data = if kind.starts_with("delete") || kind == "insertLineBreak" {
                None
            } else {
                Some(text.clone())
            };
            let cancelled = dispatch_dom_event(
                js,
                Some(id),
                DomEventInit {
                    event_type: "beforeinput".into(),
                    input_type: kind.into(),
                    data: data.clone(),
                    bubbles: true,
                    cancelable: true,
                    ..Default::default()
                },
            );
            if cancelled || js.focused_node != Some(id) {
                return true;
            }
            let Some(el) = js.doc.as_element_mut(id).filter(|el| el.can_edit()) else {
                return true;
            };
            let mut range = el.selection_range();
            if range.is_empty() && kind.starts_with("delete") {
                if kind.ends_with("Backward") {
                    range.start = next_position(&el.input_value, range.start, false, word);
                }
                if kind.ends_with("Forward") {
                    range.end = next_position(&el.input_value, range.end, true, word);
                }
            }
            if range.is_empty() && text.is_empty() {
                return true;
            }
            el.replace_range(range, &text);
            el.user_edited = true;
            self.frames.mirror_edited_field = Some(id);
            js.doc.mark_tree_mutated(id);
            dispatch_dom_event(
                js,
                Some(id),
                DomEventInit {
                    event_type: "input".into(),
                    input_type: kind.into(),
                    data,
                    bubbles: true,
                    ..Default::default()
                },
            );
            true
        })();
        js.leave_realm(prev);
        if handled {
            self.needs_repaint = true;
        }
        handled
    }

    fn mirror_key_up(&mut self, realm: u16, key: Key, code: &str, key_code: u32, mods: Modifiers) {
        self.suppress_char = false;
        self.mirror_keyboard_event(realm, "keyup", key, code, key_code, mods, false);
    }

    fn mirror_char_input(&mut self, realm: u16, ch: char) -> bool {
        if std::mem::take(&mut self.suppress_char) || ch.is_control() {
            return false;
        }
        let focused = self
            .js
            .as_ref()
            .and_then(|js| Self::mirror_focused_node(js, realm));
        let Some(id) = focused else {
            return false;
        };
        self.mirror_edit(realm, id, "insertText", ch.encode_utf8(&mut [0; 4]), false)
    }

    fn mirror_key_down(
        &mut self,
        realm: u16,
        key: Key,
        code: &str,
        key_code: u32,
        mods: Modifiers,
        repeat: bool,
    ) -> bool {
        self.suppress_char = false;
        if !mods.ctrl
            && !mods.alt
            && key != Key::Escape
            && let Some(js) = &mut self.js
        {
            js.note_user_input();
        }
        if self.mirror_keyboard_event(realm, "keydown", key, code, key_code, mods, repeat) {
            self.suppress_char = matches!(
                key,
                Key::Char(_) | Key::Space | Key::Plus | Key::Minus | Key::Unknown(_)
            );
            return true;
        }
        let Some(id) = self
            .js
            .as_ref()
            .and_then(|js| Self::mirror_focused_node(js, realm))
        else {
            return false;
        };
        let Some(js) = &mut self.js else {
            return false;
        };
        if ferrum_js::forms::disabled(&js.doc, id) {
            return false;
        }
        let Some(prev) = js.enter_active_realm(realm) else {
            return false;
        };
        if key == Key::Escape {
            move_focus(js, None, &mut self.frames.mirror_edited_field);
            js.doc.mark_dirty();
            js.leave_realm(prev);
            self.needs_repaint = true;
            return true;
        }
        let control_info = js.doc.as_element(id).map(|el| {
            (
                el.is_text_control(),
                el.tag_name.clone(),
                el.get_attr("type")
                    .is_some_and(|v| v.eq_ignore_ascii_case("password")),
                el.get_attr("role") == Some("combobox"),
                el.can_edit(),
                el.selection_ends(),
                el.selection_range(),
                el.input_value.clone(),
            )
        });
        let Some((is_text, tag_name, is_password, is_combobox, can_edit, (anchor, caret), range, value)) =
            control_info
        else {
            js.leave_realm(prev);
            return false;
        };
        if is_text {
            if mods.ctrl && !mods.alt {
                match key {
                    Key::Char('a') => {
                        if let Some(el) = js.doc.as_element_mut(id) {
                            el.selection = Some((0, el.input_value.len()));
                        }
                        js.doc.mark_tree_mutated(id);
                        js.leave_realm(prev);
                        self.needs_repaint = true;
                        return true;
                    }
                    Key::Char('c' | 'x') => {
                        let copied = !is_password
                            && !range.is_empty()
                            && set_clipboard(&self.http, &value[range]);
                        js.leave_realm(prev);
                        if copied && key == Key::Char('x') {
                            self.mirror_edit(realm, id, "deleteByCut", "", false);
                        }
                        return true;
                    }
                    Key::Char('v') => {
                        js.leave_realm(prev);
                        if can_edit
                            && let Some(text) = get_clipboard(&self.http)
                        {
                            self.mirror_edit(realm, id, "insertFromPaste", &text, false);
                        }
                        return true;
                    }
                    _ => {}
                }
            }
            if !mods.alt {
                match key {
                    Key::Left | Key::Right | Key::Home | Key::End | Key::Up | Key::Down => {
                        let to = match key {
                            Key::Left | Key::Right if !mods.shift && !range.is_empty() => {
                                if key == Key::Left {
                                    range.start
                                } else {
                                    range.end
                                }
                            }
                            Key::Left | Key::Right => {
                                next_position(&value, caret, key == Key::Right, mods.ctrl)
                            }
                            Key::Up | Key::Down if is_combobox => {
                                js.leave_realm(prev);
                                return true;
                            }
                            _ => line_position(&value, caret, key, mods.ctrl),
                        };
                        if let Some(el) = js.doc.as_element_mut(id) {
                            el.selection = Some((if mods.shift { anchor } else { to }, to));
                        }
                        js.doc.mark_tree_mutated(id);
                        js.leave_realm(prev);
                        self.needs_repaint = true;
                        return true;
                    }
                    Key::Backspace | Key::Delete => {
                        let kind = match (mods.ctrl, key == Key::Backspace) {
                            (true, true) => "deleteWordBackward",
                            (true, false) => "deleteWordForward",
                            (false, true) => "deleteContentBackward",
                            (false, false) => "deleteContentForward",
                        };
                        js.leave_realm(prev);
                        self.mirror_edit(realm, id, kind, "", mods.ctrl);
                        return true;
                    }
                    Key::Enter => {
                        let multiline = tag_name == "textarea";
                        let form = ferrum_js::forms::owner(&js.doc, id);
                        if multiline && (mods.shift || !is_combobox || form.is_none()) {
                            js.leave_realm(prev);
                            self.mirror_edit(realm, id, "insertLineBreak", "\n", false);
                            return true;
                        }
                        if let Some(form) = form {
                            if self.frames.mirror_edited_field.take() == Some(id) {
                                event(js, id, "change", true);
                            }
                            ferrum_js::forms::implicit_submit(js, form);
                            js.doc.mark_dirty();
                        }
                        js.leave_realm(prev);
                        self.needs_repaint = true;
                        return true;
                    }
                    Key::Space => {
                        js.leave_realm(prev);
                        return true;
                    }
                    _ => {}
                }
            }
        } else if js
            .doc
            .as_element(id)
            .is_some_and(|el| el.is_range_control())
            && !mods.ctrl
            && !mods.alt
            && matches!(
                key,
                Key::Left
                    | Key::Right
                    | Key::Up
                    | Key::Down
                    | Key::Home
                    | Key::End
                    | Key::PageUp
                    | Key::PageDown
            )
        {
            let rtl = js.view.styles.get(&id).is_some_and(|s| s.direction_rtl);
            let changed = if let Some(el) = js.doc.as_element_mut(id) {
                let spec = el.range_spec();
                let cur = el.range_value();
                let old_str = el.range_value_string();
                let next_val = match key {
                    Key::Home => spec.min,
                    Key::End => spec.max,
                    Key::Left => spec.step_by(
                        cur,
                        if rtl {
                            spec.step_delta()
                        } else {
                            -spec.step_delta()
                        },
                    ),
                    Key::Right => spec.step_by(
                        cur,
                        if rtl {
                            -spec.step_delta()
                        } else {
                            spec.step_delta()
                        },
                    ),
                    Key::Down => spec.step_by(cur, -spec.step_delta()),
                    Key::Up => spec.step_by(cur, spec.step_delta()),
                    Key::PageDown => spec.step_by(cur, -spec.page_delta()),
                    Key::PageUp => spec.step_by(cur, spec.page_delta()),
                    _ => cur,
                };
                let new_str = spec.format(next_val);
                if new_str != old_str {
                    el.assign_value(new_str);
                    true
                } else {
                    false
                }
            } else {
                false
            };
            if changed {
                js.doc.mark_tree_mutated(id);
                ferrum_js::forms::changed(js, id);
                self.needs_repaint = true;
            }
            js.leave_realm(prev);
            return true;
        } else if tag_name == "select"
            && matches!(key, Key::Down | Key::Up | Key::Home | Key::End)
        {
            let is_hidden = |node: NodeId| {
                js.view.styles.get(&node).map_or_else(
                    || {
                        js.doc
                            .as_element(node)
                            .is_some_and(|e| e.get_attr("hidden").is_some())
                    },
                    |st| st.display == ferrum_css::Display::None,
                )
            };
            let all_opts = ferrum_js::forms::options(&js.doc, id);
            let is_eligible = |n: NodeId| {
                !ferrum_js::forms::disabled(&js.doc, n)
                    && !is_hidden(n)
                    && !js
                        .doc
                        .ancestors(n)
                        .into_iter()
                        .take_while(|&a| a != id)
                        .any(|a| {
                            js.doc
                                .as_element(a)
                                .is_some_and(|e| e.tag_name == "optgroup")
                                && is_hidden(a)
                        })
            };
            let current = ferrum_js::forms::selected(&js.doc, id);
            let cur_pos = all_opts.iter().position(|n| current.contains(n));
            let choice = match key {
                Key::Home => all_opts.iter().copied().find(|&n| is_eligible(n)),
                Key::End => all_opts.iter().rev().copied().find(|&n| is_eligible(n)),
                Key::Up => match cur_pos {
                    Some(pos) => all_opts[..pos].iter().rev().copied().find(|&n| is_eligible(n)),
                    None => all_opts.iter().copied().find(|&n| is_eligible(n)),
                },
                _ => match cur_pos {
                    Some(pos) => all_opts[pos + 1..].iter().copied().find(|&n| is_eligible(n)),
                    None => all_opts.iter().copied().find(|&n| is_eligible(n)),
                },
            };
            if let Some(choice) = choice
                && !current.contains(&choice)
            {
                ferrum_js::forms::select_option(&mut js.doc, id, Some(choice));
                ferrum_js::forms::changed(js, id);
                self.needs_repaint = true;
            }
            js.leave_realm(prev);
            return true;
        } else if matches!(key, Key::Enter | Key::Space) && !mods.alt && !mods.ctrl {
            let trigger = matches!(tag_name.as_str(), "button" | "input" | "summary")
                || (tag_name == "a" && key == Key::Enter);
            if trigger {
                let node = ferrum_js::wrap_dom_node(js, id);
                if let Ok(ferrum_js::JsVal::Object(cb)) = js.get_prop(&node, "click") {
                    let _ = js.call_function(cb, node, &[]);
                }
                js.doc.mark_dirty();
                js.leave_realm(prev);
                self.suppress_char = key == Key::Space;
                self.needs_repaint = true;
                return true;
            }
        }
        js.leave_realm(prev);
        false
    }
}
