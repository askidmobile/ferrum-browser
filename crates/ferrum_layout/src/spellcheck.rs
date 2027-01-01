//! Pure-Rust spellcheck engine for editable inputs, textareas, and `contenteditable`
//! hosts with compact embedded English + Russian word dictionaries, custom user
//! dictionary support, Damerau-Levenshtein edit-distance 1/2 suggestion ranking,
//! HTML `spellcheck="true|false"` inheritance, and red wavy underline painting.

use ferrum_html::{Document, ElementData, NodeId};
use ferrum_render::Painter;
use std::collections::HashSet;
use std::sync::{OnceLock, RwLock};

static GLOBAL_CHECKER: OnceLock<RwLock<SpellChecker>> = OnceLock::new();

fn global_checker() -> &'static RwLock<SpellChecker> {
    GLOBAL_CHECKER.get_or_init(|| RwLock::new(SpellChecker::new()))
}

/// Replaces the process-wide custom user dictionary used during layout painting.
pub fn set_global_user_words(words: HashSet<String>) {
    global_checker()
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .set_user_words(words);
}

/// Adds a single word to the process-wide custom user dictionary.
pub fn add_global_user_word(word: &str) {
    global_checker()
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .add_word(word);
}

/// Scans `text` for misspelled words using the active process-wide dictionary.
pub fn global_find_misspelled(text: &str) -> Vec<MisspelledSpan> {
    global_checker()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .find_misspelled(text)
}

/// Returns up to `max` suggestions for `word` using the active process-wide dictionary.
pub fn global_suggest(word: &str, max: usize) -> Vec<String> {
    global_checker()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .suggest(word, max)
}

/// Returns the misspelled span overlapping byte `offset` in `text`, if any.
pub fn global_misspelled_at(text: &str, offset: usize) -> Option<MisspelledSpan> {
    global_checker()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .misspelled_at(text, offset)
}

/// One misspelled word span in UTF-8 byte offsets of its containing string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MisspelledSpan {
    pub start: usize,
    pub end: usize,
    pub word: String,
}

static EN_DICT: OnceLock<HashSet<&'static str>> = OnceLock::new();
static RU_DICT: OnceLock<HashSet<&'static str>> = OnceLock::new();

const EN_WORDS: &[&str] = &[
    "a", "about", "above", "accept", "access", "account", "across", "action", "active", "add",
    "address", "admin", "after", "again", "against", "age", "agent", "agree", "air", "all",
    "allow", "almost", "alone", "along", "already", "also", "always", "am", "among", "amount",
    "an", "and", "animal", "another", "answer", "any", "app", "apple", "apply", "archive",
    "are", "area", "around", "array", "article", "as", "ask", "at", "audio", "auto", "away",
    "back", "bad", "balance", "bar", "base", "basic", "be", "beautiful", "because", "become",
    "been", "before", "begin", "behind", "being", "below", "best", "better", "between", "big",
    "binary", "black", "blank", "block", "blog", "blue", "board", "body", "book", "bookmark",
    "bookmarks", "border", "both", "bottom", "box", "branch", "brand", "break", "bridge", "bright",
    "bring", "browser", "browsers", "buffer", "bug", "build", "building", "business", "but",
    "button", "buy", "by", "byte", "bytes",
    "cache", "call", "called", "camera", "can", "cancel", "canvas", "card", "care", "case",
    "cat", "category", "center", "change", "channel", "character", "chart", "chat", "check",
    "child", "children", "choice", "choose", "chrome", "city", "class", "clean", "clear", "click",
    "client", "clock", "close", "closed", "cloud", "code", "color", "column", "come", "command",
    "comment", "common", "commit", "company", "compare", "complete", "computer", "config",
    "confirm", "connect", "console", "contact", "content", "context", "control", "cookie",
    "cookies", "copy", "core", "correct", "cost", "could", "count", "country", "course", "cover",
    "create", "created", "current", "cursor", "custom", "cut",
    "dark", "data", "database", "date", "day", "debug", "default", "delete", "demo", "design",
    "desktop", "detail", "details", "developer", "device", "dialog", "dictionary", "did",
    "different", "direct", "directory", "disabled", "display", "do", "doc", "docs", "document",
    "does", "dog", "domain", "done", "door", "down", "download", "downloads", "draft", "drag",
    "draw", "drop", "duplicate", "during",
    "each", "early", "earth", "east", "easy", "edit", "editor", "effect", "element", "else",
    "email", "empty", "enable", "enabled", "end", "engine", "english", "enough", "enter", "entry",
    "environment", "error", "errors", "escape", "even", "event", "events", "ever", "every",
    "exact", "example", "execute", "exit", "expand", "export", "extension", "external",
    "face", "fact", "fail", "failed", "false", "family", "far", "fast", "feature", "features",
    "feed", "feedback", "feel", "ferrum", "few", "field", "file", "files", "filter", "final",
    "find", "finish", "first", "fix", "fixed", "flag", "flex", "float", "flow", "focus", "folder",
    "folders", "follow", "font", "fonts", "footer", "for", "force", "form", "format", "forward",
    "found", "frame", "free", "fresh", "friend", "from", "front", "full", "function", "future",
    "game", "general", "get", "give", "global", "go", "going", "good", "google", "great", "green",
    "grid", "group", "groups", "guide",
    "had", "half", "hand", "handle", "happy", "hard", "has", "have", "he", "head", "header",
    "health", "hear", "hello", "help", "her", "here", "hidden", "hide", "high", "him", "his",
    "history", "hold", "home", "host", "hot", "hour", "hours", "house", "how", "html", "http",
    "https",
    "icon", "idea", "if", "image", "images", "import", "important", "in", "incognito", "include",
    "index", "info", "information", "inline", "input", "inspect", "install", "instance", "into",
    "invalid", "is", "issue", "it", "item", "items", "its",
    "javascript", "job", "join", "json", "just",
    "keep", "key", "keyboard", "kind", "know",
    "label", "language", "languages", "large", "last", "late", "later", "launch", "layer",
    "layout", "learn", "least", "leave", "left", "length", "less", "let", "letter", "level",
    "library", "license", "life", "light", "like", "limit", "line", "lines", "link", "links",
    "linux", "list", "listen", "little", "live", "load", "loading", "local", "location", "lock",
    "log", "login", "long", "look", "loop", "low",
    "machine", "macos", "made", "mail", "main", "make", "man", "manage", "manager", "many",
    "map", "margin", "mark", "match", "max", "may", "me", "mean", "media", "memory", "menu",
    "merge", "message", "messages", "meta", "method", "might", "min", "minute", "minutes", "mode",
    "model", "modern", "module", "money", "month", "more", "morning", "most", "motion", "mouse",
    "move", "much", "music", "must", "mute", "muted", "my",
    "name", "native", "navigate", "navigation", "near", "need", "network", "never", "new", "news",
    "next", "night", "no", "node", "none", "normal", "north", "not", "note", "notes", "nothing",
    "now", "null", "number", "numbers",
    "object", "of", "off", "offer", "office", "often", "old", "on", "once", "one", "online",
    "only", "open", "option", "options", "or", "orange", "order", "origin", "other", "our", "out",
    "output", "outside", "over", "own",
    "pack", "package", "padding", "page", "pages", "paint", "panel", "paper", "parent", "parse",
    "parser", "part", "pass", "password", "paste", "path", "pause", "paused", "people", "per",
    "percent", "performance", "period", "permission", "person", "phone", "photo", "picture",
    "pin", "pinned", "pixel", "pixels", "place", "plain", "plan", "platform", "play", "player",
    "please", "plus", "point", "policy", "pop", "popup", "port", "position", "possible", "post",
    "power", "prefer", "press", "preview", "price", "print", "private", "problem", "process",
    "product", "profile", "profiles", "program", "progress", "project", "prompt", "property",
    "protect", "protocol", "provider", "proxy", "public", "pull", "push", "put",
    "query", "question", "quick", "quiet", "quit",
    "radio", "range", "rate", "raw", "read", "ready", "real", "receive", "recent", "record",
    "red", "redirect", "reduce", "reduced", "refresh", "region", "register", "release", "reload",
    "remote", "remove", "render", "renderer", "repeat", "replace", "reply", "report", "request",
    "required", "reset", "resize", "resolve", "resource", "resources", "response", "rest",
    "restore", "result", "results", "resume", "retry", "return", "review", "right", "role",
    "root", "round", "route", "row", "rows", "rule", "rules", "run", "running", "runtime", "rust",
    "russian",
    "safe", "same", "sample", "sandbox", "save", "saved", "say", "scale", "scheme", "screen",
    "script", "scripts", "scroll", "scrollbar", "search", "second", "seconds", "section",
    "secure", "security", "see", "seed", "select", "selected", "selection", "self", "send",
    "sense", "sent", "separate", "server", "service", "session", "set", "setting", "settings",
    "setup", "shadow", "shape", "share", "she", "shell", "shift", "short", "shortcut", "should",
    "show", "shown", "side", "sign", "signal", "simple", "since", "single", "site", "size",
    "sleep", "slice", "slider", "slow", "small", "smart", "smooth", "snapshot", "so", "socket",
    "soft", "solid", "some", "something", "soon", "sort", "sound", "source", "south", "space",
    "span", "special", "speed", "spell", "spellcheck", "spelling", "split", "stable", "stack",
    "stage", "standard", "start", "state", "static", "status", "stay", "step", "still", "stop",
    "storage", "store", "stream", "streaming", "street", "string", "strong", "struct", "style",
    "styles", "submit", "such", "suggest", "suggestion", "suggestions", "summary", "support",
    "sure", "surface", "switch", "sync", "system",
    "tab", "table", "tabs", "tag", "take", "talk", "target", "task", "tasks", "team", "tell",
    "template", "test", "testing", "tests", "text", "than", "thank", "thanks", "that", "the",
    "their", "them", "theme", "then", "there", "these", "they", "thing", "think", "this", "those",
    "though", "thread", "three", "through", "time", "timeout", "timer", "title", "to", "today",
    "toggle", "token", "too", "tool", "toolbar", "tools", "top", "total", "touch", "track",
    "tree", "true", "trust", "try", "turn", "two", "type", "types",
    "under", "undo", "unicode", "unit", "unknown", "unmute", "unpin", "until", "up", "update",
    "upload", "url", "us", "use", "used", "user", "users", "using", "usually",
    "valid", "value", "values", "variable", "vector", "verify", "version", "vertical", "very",
    "video", "view", "viewport", "visible", "visit", "visual", "voice", "volume",
    "wait", "walk", "want", "warning", "was", "watch", "water", "way", "we", "web", "webgl",
    "webpage", "website", "week", "welcome", "well", "were", "west", "what", "wheel", "when",
    "where", "which", "while", "white", "who", "whole", "why", "wide", "width", "will", "win",
    "window", "windows", "with", "within", "without", "word", "words", "work", "worker", "working",
    "workspace", "world", "would", "write", "wrong", "wrote",
    "year", "years", "yellow", "yes", "yet", "you", "your", "zero", "zoom",
];

const RU_WORDS: &[&str] = &[
    "а", "адрес", "активный", "архив", "аудио",
    "база", "безопасность", "белый", "блок", "браузер", "браузера", "будет", "будут", "бы", "был",
    "была", "были", "было", "быстро", "быть",
    "в", "ваш", "ваша", "ваши", "вверх", "ввод", "ввести", "веб", "вернуть", "версия", "весь",
    "видео", "вид", "видимый", "вкладка", "вкладки", "вкладок", "включить", "вместе", "вниз",
    "вода", "возможность", "войти", "вопрос", "восстановить", "время", "все", "всегда", "всего",
    "всё", "всех", "вставка", "второй", "вход", "вы", "выбор", "выбрать", "вывод", "выделение",
    "выполнить", "высокий", "высота", "выход",
    "где", "главная", "год", "года", "готово", "графика", "группа", "группы",
    "да", "далее", "данные", "данных", "дата", "два", "дверь", "действие", "дела", "делать",
    "день", "дерево", "диалог", "для", "длина", "дно", "до", "добавить", "документ", "дом",
    "домен", "домашняя", "дорога", "доступ", "доступность", "друг", "другой",
    "его", "её", "если", "есть", "ещё", "еще",
    "ждать", "жизнь", "журнал",
    "за", "загрузить", "загрузка", "загрузки", "загрузок", "задача", "задачи", "заголовок",
    "закладка", "закладки", "закладок", "закрыть", "замена", "записать", "запись", "запрос",
    "запуск", "защита", "звук", "здесь", "зелёный", "знак", "значение",
    "и", "идея", "из", "изменить", "изображение", "или", "им", "имя", "импорт", "индекс",
    "инкогнито", "инструменты", "интернет", "интерфейс", "информация", "искать", "использовать",
    "история", "истории", "их",
    "к", "каждый", "как", "камера", "канал", "картинка", "кнопка", "код", "когда", "команда",
    "комментарий", "компьютер", "конец", "копировать", "красный", "кэш",
    "левый", "лента", "ли", "линия", "лист", "лог", "логин", "локальный", "лучше",
    "мало", "масштаб", "меню", "место", "метод", "мир", "много", "модуль", "может", "можно",
    "мой", "мы", "мышь",
    "на", "навигация", "над", "назад", "название", "найти", "настройка", "настройки",
    "настроек", "начало", "начать", "наш", "не", "нет", "нижний", "но", "новая", "новый",
    "номер", "нормально", "нужно",
    "о", "обновить", "обновление", "обратно", "общий", "обычный", "объект", "один", "окно",
    "окна", "около", "он", "она", "они", "описание", "опция", "орфография", "основной",
    "остановить", "ответ", "открыть", "отмена", "отменить", "отправить", "ошибка", "ошибки",
    "память", "панель", "папка", "папки", "параметр", "пароль", "пауза", "первый", "перейти",
    "перенос", "письмо", "по", "повтор", "повторить", "под", "поиск", "показать", "полный",
    "пользователь", "помощь", "порядок", "последний", "после", "поток", "почему", "почта",
    "правый", "правило", "правильный", "предложение", "при", "приватный", "привет", "пример",
    "применить", "проверить", "проверка", "программа", "прогресс", "продолжить", "проект",
    "просмотр", "просто", "профиль", "профили", "процесс", "пункт", "пустой", "путь",
    "работа", "работать", "рабочий", "раз", "раздел", "размер", "разрешить", "раньше", "режим",
    "результат", "ресурс", "рисунок", "родитель", "роли", "русский", "ряд",
    "с", "сайт", "сайты", "сам", "свернуть", "светлая", "свойство", "связь", "сделать",
    "сегодня", "сейчас", "секунд", "сервер", "сервис", "сессия", "сеть", "сигнал", "синий",
    "система", "скачать", "скорость", "скрыть", "следующий", "слова", "словарь", "слово",
    "служба", "снова", "событие", "совет", "создать", "сообщение", "состояние", "сохранить",
    "спасибо", "список", "справка", "сразу", "ссылка", "ссылки", "старт", "статус", "стиль",
    "страница", "страницы", "строка", "структура", "субтитры", "схема",
    "так", "также", "там", "тест", "текущий", "текст", "тема", "теперь", "тип", "только",
    "точка", "три", "тут",
    "у", "удалить", "уже", "узел", "указать", "уровень", "условие", "успех", "установить",
    "утро",
    "файл", "файла", "файлы", "фильтр", "фокус", "фон", "форма", "формат", "фото", "функция",
    "хорошо", "хост", "хранилище",
    "цвет", "цель", "центр",
    "час", "часто", "часть", "человек", "через", "чёрный", "число", "что", "чтобы",
    "шаг", "ширина", "шрифт",
    "экран", "экспорт", "элемент", "это", "этот",
    "я", "язык", "ярко",
];

fn en_dict() -> &'static HashSet<&'static str> {
    EN_DICT.get_or_init(|| EN_WORDS.iter().copied().collect())
}

fn ru_dict() -> &'static HashSet<&'static str> {
    RU_DICT.get_or_init(|| RU_WORDS.iter().copied().collect())
}

#[derive(Debug, Clone, Default)]
pub struct SpellChecker {
    user_words: HashSet<String>,
}

impl SpellChecker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_user_words<I, S>(words: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let mut sc = Self::default();
        for w in words {
            sc.add_word(&w.into());
        }
        sc
    }

    pub fn add_word(&mut self, word: &str) {
        let norm = normalize_word(word);
        if !norm.is_empty() {
            self.user_words.insert(norm);
        }
    }

    pub fn set_user_words(&mut self, words: HashSet<String>) {
        self.user_words = words
            .into_iter()
            .map(|w| normalize_word(&w))
            .filter(|w| !w.is_empty())
            .collect();
    }

    pub fn user_words(&self) -> &HashSet<String> {
        &self.user_words
    }

    /// True if `word` is valid, skipped (number/acronym/URL-like), or known in EN/RU/user dicts.
    pub fn check_word(&self, word: &str) -> bool {
        let clean = word.trim_matches(|c: char| !is_word_char(c));
        if clean.is_empty() {
            return true;
        }
        let char_count = clean.chars().count();
        if char_count <= 1 {
            return true;
        }
        // Skip tokens with digits or underscores (identifiers, versions, URLs).
        if clean.chars().any(|c| c.is_ascii_digit() || c == '_') {
            return true;
        }
        // Skip short ALL-CAPS acronyms (e.g. HTML, CSS, HTTP, API).
        if char_count <= 5 && clean.chars().all(|c| !c.is_alphabetic() || c.is_uppercase()) {
            return true;
        }
        let lower = normalize_word(clean);
        if en_dict().contains(lower.as_str())
            || ru_dict().contains(lower.as_str())
            || self.user_words.contains(&lower)
        {
            return true;
        }
        // Conservative English regular inflection fallback (`-s`, `-es`, `-ed`, `-ing`).
        if lower.is_ascii() {
            for suffix in ["s", "es", "ed", "ing"] {
                if let Some(stem) = lower.strip_suffix(suffix)
                    && stem.len() >= 3
                    && en_dict().contains(stem)
                {
                    return true;
                }
            }
        }
        false
    }

    /// Scans `text` and returns all misspelled word byte spans.
    pub fn find_misspelled(&self, text: &str) -> Vec<MisspelledSpan> {
        let mut out = Vec::new();
        for (start, end, word) in iter_words(text) {
            if !self.check_word(word) {
                out.push(MisspelledSpan {
                    start,
                    end,
                    word: word.to_owned(),
                });
            }
        }
        out
    }

    /// Finds the misspelled word span overlapping or adjacent to UTF-8 byte `offset`.
    pub fn misspelled_at(&self, text: &str, offset: usize) -> Option<MisspelledSpan> {
        for (start, end, word) in iter_words(text) {
            if offset >= start && offset <= end && !self.check_word(word) {
                return Some(MisspelledSpan {
                    start,
                    end,
                    word: word.to_owned(),
                });
            }
        }
        None
    }

    /// Generates up to `max` spelling suggestions ranked by Damerau-Levenshtein
    /// edit distance (`1` or `2`) and shared prefix length, preserving word casing.
    pub fn suggest(&self, word: &str, max: usize) -> Vec<String> {
        if max == 0 {
            return Vec::new();
        }
        let clean = word.trim_matches(|c: char| !is_word_char(c));
        let target = normalize_word(clean);
        let tchars: Vec<char> = target.chars().collect();
        if tchars.is_empty() || tchars.len() > 32 {
            return Vec::new();
        }
        let is_cyrillic = tchars.iter().any(|&c| ('\u{0400}'..='\u{04FF}').contains(&c));
        let all_upper = tchars.len() > 1 && clean.chars().all(|c| !c.is_alphabetic() || c.is_uppercase());
        let title_case = clean
            .chars()
            .next()
            .is_some_and(char::is_uppercase)
            && !all_upper;

        let max_dist = if tchars.len() <= 3 { 1 } else { 2 };
        let dict: &[&str] = if is_cyrillic { RU_WORDS } else { EN_WORDS };

        let mut scored: Vec<(usize, usize, String)> = Vec::new();
        let mut seen = HashSet::new();

        let mut consider = |cand: &str| {
            if cand == target || !seen.insert(cand.to_owned()) {
                return;
            }
            let cchars: Vec<char> = cand.chars().collect();
            let diff = cchars.len().abs_diff(tchars.len());
            if diff > max_dist {
                return;
            }
            let dist = damerau_levenshtein(&tchars, &cchars, max_dist);
            if dist > 0 && dist <= max_dist {
                let common = tchars
                    .iter()
                    .zip(cchars.iter())
                    .take_while(|(a, b)| a == b)
                    .count();
                let formatted = apply_case(cand, all_upper, title_case);
                scored.push((dist, usize::MAX - common, formatted));
            }
        };

        for &w in dict {
            consider(w);
        }
        for w in &self.user_words {
            let w_cyr = w.chars().any(|c| ('\u{0400}'..='\u{04FF}').contains(&c));
            if w_cyr == is_cyrillic {
                consider(w);
            }
        }

        scored.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
        scored.into_iter().take(max).map(|(_, _, w)| w).collect()
    }
}

/// Evaluates effective HTML `spellcheck` attribute state for an element,
/// honoring nearest ancestor `spellcheck="true|false"` override.
pub fn should_spellcheck(doc: &Document, node_id: NodeId, el: &ElementData) -> bool {
    if el.disabled || el.get_attr("readonly").is_some() {
        return false;
    }
    if el.tag_name == "input" {
        let ty = el.get_attr("type").unwrap_or("text").to_ascii_lowercase();
        if !matches!(ty.as_str(), "text" | "search") {
            return false;
        }
    }
    let mut cur = Some(node_id);
    while let Some(nid) = cur {
        if let Some(node_el) = doc.as_element(nid)
            && let Some(raw) = node_el.get_attr("spellcheck")
        {
            let lower = raw.trim().to_ascii_lowercase();
            if lower == "false" {
                return false;
            }
            if lower == "true" || lower.is_empty() {
                return true;
            }
        }
        cur = doc.nodes[nid.0].parent;
    }
    true
}

/// True when `node_id` sits inside an active `contenteditable` editing host.
pub fn is_inside_content_editable(doc: &Document, node_id: NodeId) -> bool {
    let mut cur = Some(node_id);
    while let Some(nid) = cur {
        if let Some(el) = doc.as_element(nid)
            && let Some(raw) = el.get_attr("contenteditable")
        {
            let lower = raw.trim().to_ascii_lowercase();
            if lower == "false" {
                return false;
            }
            if lower.is_empty() || lower == "true" || lower == "plaintext-only" {
                return true;
            }
        }
        cur = doc.nodes[nid.0].parent;
    }
    false
}

/// Renders a crisp red wavy spellcheck underline using `Painter::fill_rect`.
pub fn draw_wavy_underline(
    painter: &mut Painter,
    x: f32,
    y: f32,
    width: f32,
    zoom: f32,
    color: [u8; 4],
) {
    if width <= 1.0 {
        return;
    }
    let step = (2.0 * zoom).max(2.0);
    let amp = (1.5 * zoom).max(1.0);
    let thick = (1.2 * zoom).max(1.0);
    let mut cx = x;
    let end = x + width;
    let mut up = false;
    while cx < end {
        let seg_w = step.min(end - cx);
        let sy = if up { y - amp * 0.5 } else { y + amp * 0.5 };
        painter.fill_rect(cx, sy, seg_w, thick, color);
        cx += step;
        up = !up;
    }
}

fn is_word_char(c: char) -> bool {
    c.is_alphabetic() || c == '\'' || c == '-'
}

fn normalize_word(word: &str) -> String {
    word.to_lowercase().replace('ё', "е")
}

fn apply_case(word: &str, all_upper: bool, title_case: bool) -> String {
    if all_upper {
        word.to_uppercase()
    } else if title_case {
        let mut chars = word.chars();
        match chars.next() {
            Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
            None => String::new(),
        }
    } else {
        word.to_owned()
    }
}

fn iter_words(text: &str) -> Vec<(usize, usize, &str)> {
    let mut out = Vec::new();
    let mut start: Option<usize> = None;
    for (idx, ch) in text.char_indices() {
        if is_word_char(ch) {
            if start.is_none() {
                start = Some(idx);
            }
        } else if let Some(s) = start.take() {
            let trimmed = text[s..idx].trim_matches(|c| c == '\'' || c == '-');
            if !trimmed.is_empty() {
                let lead = text[s..idx].len() - text[s..idx].trim_start_matches(|c| c == '\'' || c == '-').len();
                let ws = s + lead;
                out.push((ws, ws + trimmed.len(), trimmed));
            }
        }
    }
    if let Some(s) = start {
        let idx = text.len();
        let trimmed = text[s..idx].trim_matches(|c| c == '\'' || c == '-');
        if !trimmed.is_empty() {
            let lead = text[s..idx].len() - text[s..idx].trim_start_matches(|c| c == '\'' || c == '-').len();
            let ws = s + lead;
            out.push((ws, ws + trimmed.len(), trimmed));
        }
    }
    out
}

/// Optimal String Alignment (restricted Damerau-Levenshtein) bounded by `max_dist`.
fn damerau_levenshtein(a: &[char], b: &[char], max_dist: usize) -> usize {
    let n = a.len();
    let m = b.len();
    if n.abs_diff(m) > max_dist {
        return max_dist + 1;
    }
    let mut d = vec![vec![0usize; m + 1]; n + 1];
    for (i, row) in d.iter_mut().enumerate().take(n + 1) {
        row[0] = i;
    }
    for (j, cell) in d[0].iter_mut().enumerate().take(m + 1) {
        *cell = j;
    }
    for i in 1..=n {
        let mut row_min = usize::MAX;
        for j in 1..=m {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let mut val = (d[i - 1][j] + 1)
                .min(d[i][j - 1] + 1)
                .min(d[i - 1][j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                val = val.min(d[i - 2][j - 2] + 1);
            }
            d[i][j] = val;
            row_min = row_min.min(val);
        }
        if row_min > max_dist {
            return max_dist + 1;
        }
    }
    d[n][m]
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrum_html::parse_html;

    #[test]
    fn english_and_russian_spellcheck_and_suggestions() {
        let mut sc = SpellChecker::new();
        assert!(sc.check_word("hello"));
        assert!(sc.check_word("browser"));
        assert!(sc.check_word("браузер"));
        assert!(sc.check_word("привет"));
        assert!(sc.check_word("HTML"));
        assert!(sc.check_word("v2"));

        assert!(!sc.check_word("teh"));
        let sugg = sc.suggest("Teh", 5);
        assert!(sugg.iter().any(|s| s == "The"), "got {sugg:?}");

        assert!(!sc.check_word("превет"));
        let ru_sugg = sc.suggest("превет", 5);
        assert!(ru_sugg.iter().any(|s| s == "привет"), "got {ru_sugg:?}");

        let spans = sc.find_misspelled("hello teh world превет");
        assert_eq!(spans.len(), 2);
        assert_eq!(spans[0].word, "teh");
        assert_eq!(spans[1].word, "превет");

        sc.add_word("ferrumx");
        assert!(sc.check_word("FerrumX"));
    }

    #[test]
    fn spellcheck_attribute_inheritance_and_input_types() {
        let doc = parse_html(
            r#"<div spellcheck="false"><textarea id="off"></textarea>
               <textarea id="on" spellcheck="true"></textarea></div>
               <input id="pw" type="password">
               <input id="url" type="url">
               <input id="txt" type="text">
               <div id="ce" contenteditable="true"><span id="inner">hi</span></div>"#,
        );
        let check = |id: &str| {
            let nid = doc.get_element_by_id(id).unwrap();
            should_spellcheck(&doc, nid, doc.as_element(nid).unwrap())
        };
        assert!(!check("off"));
        assert!(check("on"));
        assert!(!check("pw"));
        assert!(!check("url"));
        assert!(check("txt"));
        assert!(is_inside_content_editable(&doc, doc.get_element_by_id("inner").unwrap()));
        assert!(!is_inside_content_editable(&doc, doc.get_element_by_id("txt").unwrap()));
    }
}
