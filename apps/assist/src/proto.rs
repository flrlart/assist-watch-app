//! Кадры протокола «часы ↔ телефон» (v1). Магия 0xA5, тип — второй байт.
//! Все многобайтовые поля — little-endian, лишних байт в кадре нет.

pub const MAGIC: u8 = 0xA5;
pub const VERSION: u8 = 1;

// часы → телефон
pub const HELLO: u8 = 0x01;
pub const REC_START: u8 = 0x02;
pub const AUDIO: u8 = 0x03;
pub const MIC_FAIL: u8 = 0x04;
pub const REC_END: u8 = 0x05;
pub const CANCEL: u8 = 0x06;
pub const ACK: u8 = 0x07;

// телефон → часы
pub const WELCOME: u8 = 0x08;
pub const USE_PHONE_MIC: u8 = 0x09;
pub const STAGE: u8 = 0x0A;
pub const ANS_BEGIN: u8 = 0x0B;
pub const ANS_CHUNK: u8 = 0x0C;
pub const ANS_END: u8 = 0x0D;
pub const ERR: u8 = 0x0E;

// коды ошибок ERR
pub const ERR_GENERIC: u8 = 0;
pub const ERR_NO_SPEECH: u8 = 1;
pub const ERR_CLOUD: u8 = 2;
pub const ERR_NO_ASR: u8 = 3;
pub const ERR_NO_LLM: u8 = 4;
pub const ERR_MIC: u8 = 6;
pub const ERR_PHONE_MIC: u8 = 7;
pub const ERR_ANSWER: u8 = 8;

/// Стадии обработки в STAGE.
pub const STAGE_RECOGNIZING: u8 = 0;
pub const STAGE_THINKING: u8 = 1;

pub fn hello(launch: u32) -> [u8; 7] {
    let l = launch.to_le_bytes();
    [MAGIC, HELLO, VERSION, l[0], l[1], l[2], l[3]]
}

pub fn rec_start(req: u16) -> [u8; 4] {
    let r = req.to_le_bytes();
    [MAGIC, REC_START, r[0], r[1]]
}

pub fn mic_fail(req: u16) -> [u8; 4] {
    let r = req.to_le_bytes();
    [MAGIC, MIC_FAIL, r[0], r[1]]
}

/// `end_seq` — следующий номер блока после последнего отправленного.
pub fn rec_end(req: u16, end_seq: u8) -> [u8; 5] {
    let r = req.to_le_bytes();
    [MAGIC, REC_END, r[0], r[1], end_seq]
}

pub fn cancel(req: u16) -> [u8; 4] {
    let r = req.to_le_bytes();
    [MAGIC, CANCEL, r[0], r[1]]
}

pub fn ack(seq: u8) -> [u8; 3] {
    [MAGIC, ACK, seq]
}

/// Разобранное сообщение телефона (заимствует байты из буфера приёма).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum In<'a> {
    Welcome { ver: u8, online: bool },
    UsePhoneMic { req: u16 },
    Stage { req: u16, stage: u8 },
    AnsBegin { req: u16 },
    AnsChunk { req: u16, seq: u8, text: &'a [u8] },
    AnsEnd { req: u16 },
    Err { req: u16, code: u8 },
}

fn u16le(b: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([b[i], b[i + 1]])
}

pub fn parse(m: &[u8]) -> Option<In<'_>> {
    if m.len() < 4 || m[0] != MAGIC {
        return None;
    }
    match m[1] {
        WELCOME => Some(In::Welcome { ver: m[2], online: m[3] != 0 }),
        USE_PHONE_MIC => Some(In::UsePhoneMic { req: u16le(m, 2) }),
        STAGE if m.len() >= 5 => Some(In::Stage { req: u16le(m, 2), stage: m[4] }),
        ANS_BEGIN => Some(In::AnsBegin { req: u16le(m, 2) }),
        ANS_CHUNK if m.len() >= 6 => Some(In::AnsChunk { req: u16le(m, 2), seq: m[4], text: &m[5..] }),
        ANS_END => Some(In::AnsEnd { req: u16le(m, 2) }),
        ERR if m.len() >= 5 => Some(In::Err { req: u16le(m, 2), code: m[4] }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_frames() {
        assert_eq!(hello(0x11223344), [0xA5, 0x01, 1, 0x44, 0x33, 0x22, 0x11]);
        assert_eq!(rec_start(0x1234), [0xA5, 0x02, 0x34, 0x12]);
        assert_eq!(mic_fail(1), [0xA5, 0x04, 1, 0]);
        assert_eq!(rec_end(0x1234, 7), [0xA5, 0x05, 0x34, 0x12, 7]);
        assert_eq!(cancel(0xFFFF), [0xA5, 0x06, 0xFF, 0xFF]);
        assert_eq!(ack(9), [0xA5, 0x07, 9]);
    }

    #[test]
    fn parses_phone_messages() {
        assert_eq!(parse(&[0xA5, WELCOME, 1, 1]), Some(In::Welcome { ver: 1, online: true }));
        assert_eq!(parse(&[0xA5, USE_PHONE_MIC, 5, 0]), Some(In::UsePhoneMic { req: 5 }));
        assert_eq!(parse(&[0xA5, STAGE, 5, 0, 1]), Some(In::Stage { req: 5, stage: 1 }));
        assert_eq!(parse(&[0xA5, ANS_BEGIN, 5, 0]), Some(In::AnsBegin { req: 5 }));
        assert_eq!(parse(&[0xA5, ANS_CHUNK, 5, 0, 3, b'h', b'i']),
                   Some(In::AnsChunk { req: 5, seq: 3, text: b"hi" }));
        assert_eq!(parse(&[0xA5, ANS_END, 5, 0]), Some(In::AnsEnd { req: 5 }));
        assert_eq!(parse(&[0xA5, ERR, 5, 0, 6]), Some(In::Err { req: 5, code: 6 }));
        assert_eq!(parse(&[0xA4, WELCOME, 1, 1]), None);
        assert_eq!(parse(&[0xA5, ANS_CHUNK, 5, 0]), None, "no seq");
        assert_eq!(parse(&[0xA5, 0x7F, 0, 0, 0]), None);
    }
}
