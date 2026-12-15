//! Text control state shared by the DOM, layout and native input.
use crate::ElementData;
use std::ops::Range;
impl ElementData {
    pub fn is_text_control(&self) -> bool {
        self.tag_name == "textarea"
            || (self.tag_name == "input"
                && !matches!(
                    self.get_attr("type")
                        .unwrap_or("text")
                        .to_ascii_lowercase()
                        .as_str(),
                    "hidden"
                        | "button"
                        | "reset"
                        | "submit"
                        | "radio"
                        | "checkbox"
                        | "image"
                        | "file"
                        | "range"
                        | "color"
                ))
    }
    pub fn can_edit(&self) -> bool {
        self.is_text_control() && !self.disabled && self.get_attr("readonly").is_none()
    }
    pub fn selection_ends(&self) -> (usize, usize) {
        let s = &self.input_value;
        let (anchor, caret) = self.selection.unwrap_or((s.len(), s.len()));
        (
            s.floor_char_boundary(anchor.min(s.len())),
            s.floor_char_boundary(caret.min(s.len())),
        )
    }
    pub fn selection_range(&self) -> Range<usize> {
        let (a, b) = self.selection_ends();
        a.min(b)..a.max(b)
    }
    pub fn selection_utf16(&self) -> (usize, usize) {
        let range = self.selection_range();
        let start = self.input_value[..range.start].encode_utf16().count();
        (
            start,
            start + self.input_value[range].encode_utf16().count(),
        )
    }
    pub fn utf16_to_byte(&self, offset: usize) -> usize {
        let mut units = 0;
        for (i, c) in self.input_value.char_indices() {
            units += c.len_utf16();
            if units > offset {
                return i;
            }
        }
        self.input_value.len()
    }
    pub fn set_selection_utf16(&mut self, start: usize, end: usize, backward: bool) {
        let end_byte = self.utf16_to_byte(end);
        let start_byte = self.utf16_to_byte(start).min(end_byte);
        self.selection = Some(if backward {
            (end_byte, start_byte)
        } else {
            (start_byte, end_byte)
        });
    }
    pub fn assign_value(&mut self, value: String) {
        self.dirty_value = true;
        self.user_edited = false;
        if value != self.input_value {
            self.input_value = value;
            self.selection = None;
        }
    }
    pub fn replace_range(&mut self, range: Range<usize>, text: &str) {
        self.user_edited = false;
        let pos = range.start + text.len();
        self.input_value.replace_range(range, text);
        self.selection = Some((pos, pos));
        self.dirty_value = true;
    }

    /// Apply length limits to inserted text, never to existing user input.
    pub fn prepare_input(&self, text: &str) -> String {
        let mut result = if self.tag_name == "input" {
            text.replace(['\n', '\r'], "")
        } else {
            text.replace("\r\n", "\n").replace('\r', "\n")
        };
        if let Some(maximum) = self
            .get_attr("maxlength")
            .and_then(|v| v.trim().parse::<usize>().ok())
        {
            let range = self.selection_range();
            let retained = self.input_value[..range.start].encode_utf16().count()
                + self.input_value[range.end..].encode_utf16().count();
            let mut space = maximum.saturating_sub(retained);
            for (i, c) in result.char_indices() {
                if c.len_utf16() > space {
                    result.truncate(i);
                    break;
                }
                space -= c.len_utf16();
            }
        }
        result
    }
}
