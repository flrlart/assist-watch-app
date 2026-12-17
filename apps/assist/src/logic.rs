//! Чистая логика приложения без SDK: буфер ответа, перенос строк, номера запросов.
//! Проверяется обычными тестами на хосте.

pub const HOLD_MS: u32 = 600;
pub const MAX_REC_MS: u32 = 60_000;
pub const HELLO_RETRY_MS: u32 = 1_500;
pub const SNAPSHOT_MS: u32 = 2_000;
pub const TICK_MS: u32 = 16;
pub const SLOW_MS: u32 = 200;
pub const IDLE_MS: u32 = 1_000;

/// Буфер ответа: до 4096 байт вместе с ASCII-многоточием `...`.
pub const ANSWER_MAX: usize = 4096;
/// Место под сам текст: три байта зарезервированы под `...`.
pub const ANSWER_TEXT_CAP: usize = ANSWER_MAX - 3;

/// Следующий номер запроса: с 1, через 0 при переполнении.
pub fn next_req(cur: u16) -> u16 {
    let n = cur.wrapping_add(1);
    if n == 0 { 1 } else { n }
}

/// Ответ сервера: валидный UTF-8, не длиннее `ANSWER_MAX`.
/// При переполнении обрезается по границе слова (если она рядом) или символа и получает `...`.
pub struct Answer {
    buf: [u8; ANSWER_MAX],
    len: usize,
    overflow: bool,
}

impl Answer {
    pub const fn new() -> Answer {
        Answer { buf: [0; ANSWER_MAX], len: 0, overflow: false }
    }

    pub fn clear(&mut self) {
        self.len = 0;
        self.overflow = false;
    }

    pub fn as_str(&self) -> &str {
        core::str::from_utf8(&self.buf[..self.len]).unwrap_or("")
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn is_overflow(&self) -> bool {
        self.overflow
    }

    /// Добавляет кусок ответа (валидный UTF-8). Возвращает true, если текст изменился.
    pub fn push(&mut self, chunk: &[u8]) -> bool {
        if self.overflow || chunk.is_empty() {
            return false;
        }
        let avail = ANSWER_TEXT_CAP - self.len;
        if chunk.len() <= avail {
            self.buf[self.len..self.len + chunk.len()].copy_from_slice(chunk);
            self.len += chunk.len();
            return true;
        }
        let Ok(s) = core::str::from_utf8(chunk) else {
            // Телефон всегда шлёт валидный UTF-8; на всякий случай просто закрываем ответ.
            self.finish_ellipsis();
            return true;
        };
        let mut take = avail.min(s.len());
        while take > 0 && !s.is_char_boundary(take) {
            take -= 1;
        }
        self.buf[self.len..self.len + take].copy_from_slice(&s.as_bytes()[..take]);
        self.len += take;

        let next_ws = matches!(s.as_bytes()[take], b' ' | b'\n' | b'\t' | b'\r');
        let prev_ws = self.len == 0
            || matches!(self.buf[self.len - 1], b' ' | b'\n' | b'\t' | b'\r');
        if !next_ws && !prev_ws {
            // Разрез посреди слова: отступаем к последнему пробелу, если он недалеко.
            if let Some(pos) = self.buf[..self.len].iter().rposition(|&b| b == b' ' || b == b'\n') {
                if pos > 0 && self.len - pos <= 48 {
                    self.len = pos;
                }
            }
        }
        self.finish_ellipsis();
        true
    }

    fn finish_ellipsis(&mut self) {
        while self.len > 0 && matches!(self.buf[self.len - 1], b' ' | b'\n' | b'\t' | b'\r') {
            self.len -= 1;
        }
        // len <= ANSWER_TEXT_CAP, значит len + 3 <= ANSWER_MAX
        self.buf[self.len..self.len + 3].copy_from_slice(b"...");
        self.len += 3;
        self.overflow = true;
    }
}

/// Одна строка переноса: `(начало, конец, начало следующей)` в байтах исходного текста.
/// Слова переносятся целиком; слово длиннее `cells` режется по символам; `\n` — жёсткий перенос.
pub fn line_from(text: &str, from: usize, cells: usize) -> Option<(usize, usize, usize)> {
    if from >= text.len() || cells == 0 {
        return None;
    }
    let bytes = text.as_bytes();
    let mut start = from;
    while start < bytes.len() && bytes[start] == b' ' {
        start += 1;
    }
    if start >= bytes.len() {
        return None;
    }
    if bytes[start] == b'\n' {
        return Some((start, start, start + 1));
    }
    let rest = &text[start..];
    let mut n = 0usize;
    let mut last_space: Option<usize> = None;
    for (i, ch) in rest.char_indices() {
        if ch == '\n' {
            return Some((start, start + i, start + i + 1));
        }
        if n == cells {
            if ch == ' ' {
                return Some((start, start + i, start + i + 1));
            }
            return match last_space {
                Some(j) if j > 0 => Some((start, start + j, start + j + 1)),
                _ => Some((start, start + i, start + i)),
            };
        }
        if ch == ' ' {
            last_space = Some(i);
        }
        n += 1;
    }
    let mut end = text.len();
    while end > start && bytes[end - 1] == b' ' {
        end -= 1;
    }
    Some((start, end, text.len()))
}

/// Строка номер `index` при переносе на `cells` символов.
pub fn line_at(text: &str, cells: usize, index: usize) -> Option<(usize, usize)> {
    let mut from = 0usize;
    let mut i = 0usize;
    loop {
        let (s, e, next) = line_from(text, from, cells)?;
        if i == index {
            return Some((s, e));
        }
        i += 1;
        if next <= from || next >= text.len() {
            return None;
        }
        from = next;
    }
}

/// Сколько всего строк займёт текст.
pub fn wrap_count(text: &str, cells: usize) -> usize {
    let mut from = 0usize;
    let mut n = 0usize;
    while let Some((_, _, next)) = line_from(text, from, cells) {
        n += 1;
        if next <= from || next >= text.len() {
            break;
        }
        from = next;
    }
    n
}

/// Максимальное смещение прокрутки (в строках) для `total` строк в окне из `visible`.
pub fn scroll_max(total: usize, visible: usize) -> usize {
    total.saturating_sub(visible)
}

/// Текст ошибки по коду `ERR` из протокола.
pub fn error_text(code: u8) -> &'static str {
    match code {
        1 => "речь не распознана",
        2 => "облако недоступно",
        3 => "модель распознавания не установлена",
        4 => "модель ответов не установлена",
        6 => "микрофон недоступен",
        7 => "микрофон телефона недоступен",
        8 => "не удалось получить ответ",
        _ => "не удалось получить ответ",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn req_ids_wrap_skipping_zero() {
        assert_eq!(next_req(0), 1);
        assert_eq!(next_req(1), 2);
        assert_eq!(next_req(0xFFFE), 0xFFFF);
        assert_eq!(next_req(0xFFFF), 1);
    }

    #[test]
    fn fits_exactly_without_ellipsis() {
        let mut a = Answer::new();
        let chunk = [b'x'; 100];
        for _ in 0..40 {
            a.push(&chunk);
        }
        // 4000 байт — влезает целиком
        assert_eq!(a.as_str().len(), 4000);
        assert!(!a.is_overflow());
        // ещё 93 байта — ровно 4093, всё ещё без многоточия
        a.push(&[b'y'; 93]);
        assert_eq!(a.as_str().len(), ANSWER_TEXT_CAP);
        assert!(!a.is_overflow());
        assert!(!a.as_str().ends_with("..."));
        // следующий байт вызывает переполнение
        a.push(b"z");
        assert!(a.is_overflow());
        assert!(a.as_str().ends_with("..."));
        assert_eq!(a.as_str().len(), ANSWER_TEXT_CAP + 3);
    }

    #[test]
    fn overflow_trims_to_word_boundary() {
        let mut a = Answer::new();
        let mut text = String::new();
        while text.len() < 4090 {
            text.push_str("слово ");
        }
        a.push(text.as_bytes());
        a.push(b"tail");
        let s = a.as_str();
        assert!(a.is_overflow());
        assert!(s.ends_with("..."));
        assert!(s.len() <= ANSWER_MAX);
        let body = &s[..s.len() - 3];
        assert!(!body.ends_with(' '));
        assert!(!body.ends_with('\n'));
        // последний кусок — целое слово
        let last = body.rsplit(' ').next().unwrap();
        assert_eq!(last, "слово");
    }

    #[test]
    fn overflow_keeps_utf8_chars() {
        let mut a = Answer::new();
        // кириллица: по 2 байта; 2046 символов = 4092 байта, следующий символ не влезает целиком
        let chunk = "я".repeat(2100);
        a.push(chunk.as_bytes());
        let s = a.as_str();
        assert!(a.is_overflow());
        assert!(s.ends_with("..."));
        assert!(s.len() <= ANSWER_MAX);
        assert_eq!(s.len() % 2, 1); // ... нечётно, текст чётный
        assert!(s.trim_end_matches('.').chars().all(|c| c == 'я'));
    }

    #[test]
    fn overflow_after_full_buffer() {
        let mut a = Answer::new();
        a.push(&[b'a'; ANSWER_TEXT_CAP]);
        a.push(b"more");
        let s = a.as_str();
        assert!(a.is_overflow());
        assert!(s.ends_with("..."));
        assert_eq!(s.len(), ANSWER_TEXT_CAP + 3);
    }

    #[test]
    fn wraps_words_and_newlines() {
        let t = "привет мир это длинная строка\nновая строка";
        let mut from = 0;
        let mut lines = std::vec::Vec::new();
        while let Some((s, e, next)) = line_from(t, from, 10) {
            lines.push(&t[s..e]);
            if next <= from || next >= t.len() {
                break;
            }
            from = next;
        }
        assert_eq!(lines, std::vec!["привет мир", "это", "длинная", "строка", "новая", "строка"]);
        assert_eq!(wrap_count(t, 10), 6);
        assert_eq!(line_at(t, 10, 1), Some((20, 26)));
        assert_eq!(line_at(t, 10, 5), Some((66, 78)));
        assert_eq!(line_at(t, 10, 6), None);
    }

    #[test]
    fn wraps_long_word_by_chars() {
        let t = "abcdefghijkl";
        let (s, e, next) = line_from(t, 0, 5).unwrap();
        assert_eq!(&t[s..e], "abcde");
        assert_eq!(next, 5);
        let (s, e, _) = line_from(t, 5, 5).unwrap();
        assert_eq!(&t[s..e], "fghij");
    }

    #[test]
    fn empty_answer_and_scroll() {
        let a = Answer::new();
        assert!(a.is_empty());
        assert_eq!(a.as_str(), "");
        assert_eq!(scroll_max(15, 10), 5);
        assert_eq!(scroll_max(3, 10), 0);
    }
}
