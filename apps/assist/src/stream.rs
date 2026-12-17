//! Микрофон часов: речь 8 кГц кодируется в блоки IMA ADPCM и уходит в телефон.
//!
//! Кадр AUDIO: `[A5, 03, req_lo, req_hi, seq]` + блок 123 байта
//! (3 байта заголовка ADPCM + 120 байт кодов), ровно 128 байт.
//! 33 кадра в секунду, около 4.2 КБ/с.

use cmf_wp2_app::adpcm::{self, State, BLOCK_HEADER};
use cmf_wp2_app::mic::Voice;
use cmf_wp2_app::{Api, MSG_MAX};

use crate::proto;

/// Отсчётов (8 кГц) в одном кадре.
pub const BLOCK_SAMPLES: usize = 240;
const BLOCK_BYTES: usize = BLOCK_HEADER + BLOCK_SAMPLES / 2;
const HEADER: usize = 5;
const _: () = assert!(HEADER + BLOCK_BYTES == MSG_MAX);
/// Буфер под один блок и запас на одно чтение; если отправка не успевает, новые отсчёты отбрасываются.
const CAP: usize = BLOCK_SAMPLES + 64;
/// Реальный микрофон часов всегда отдаёт два канала, поэтому не тратим 400 мс на их измерение.
const ASSUME_STEREO: bool = true;

#[derive(PartialEq, Eq, Clone, Copy)]
pub enum Svc {
    /// Пишем (или нечего делать).
    Run,
    /// Запись остановлена и всё уже отправлено: можно слать REC_END и закрывать микрофон.
    Drained,
    /// Микрофон перестал читаться.
    MicFailed,
}

pub struct Stream {
    voice: Option<Voice>,
    samples: [i16; CAP],
    len: usize,
    state: State,
    seq: u8,
    /// Кадр AUDIO, собранный заранее и ждущий места в outbox.
    msg: [u8; MSG_MAX],
    pending: usize,
    stopping: bool,
}

impl Stream {
    pub const fn new() -> Stream {
        Stream {
            voice: None,
            samples: [0; CAP],
            len: 0,
            state: State { predictor: 0, index: 0 },
            seq: 0,
            msg: [0; MSG_MAX],
            pending: 0,
            stopping: false,
        }
    }

    pub fn running(&self) -> bool {
        self.voice.is_some()
    }

    /// Номер следующего блока (он же `endSeq` для REC_END).
    pub fn end_seq(&self) -> u8 {
        self.seq
    }

    /// Открывает микрофон. false — микрофон не открылся (тогда телефон шлёт MIC_FAIL).
    pub fn start(&mut self, api: &Api, req: u16) -> bool {
        self.close(api);
        let (mut v, rc) = Voice::start(api);
        if rc < 0 {
            Voice::stop(api);
            return false;
        }
        if ASSUME_STEREO {
            v.channels = 2;
        }
        self.voice = Some(v);
        self.len = 0;
        self.pending = 0;
        self.seq = 0;
        self.state = State { predictor: 0, index: 0 };
        self.stopping = false;
        let r = req.to_le_bytes();
        self.msg[..HEADER].copy_from_slice(&[proto::MAGIC, proto::AUDIO, r[0], r[1], 0]);
        true
    }

    /// Палец отпущен (или вышло 60 секунд): досылаем уже записанное, потом `service` скажет `Drained`.
    pub fn request_stop(&mut self) {
        self.stopping = true;
    }

    /// Закрывает микрофон и выбрасывает неотправленное.
    pub fn close(&mut self, api: &Api) {
        if self.voice.take().is_some() {
            Voice::stop(api);
        }
        self.len = 0;
        self.pending = 0;
        self.stopping = false;
    }

    /// Вызывать часто (каждые ~16 мс), пока идёт запись.
    pub fn service(&mut self, api: &Api) -> Svc {
        let Self { voice, samples, len, .. } = self;
        let Some(v) = voice else { return Svc::Run };
        let rc = v.pump(api, |s| {
            if *len < CAP {
                samples[*len] = s;
                *len += 1;
            }
        });
        if rc < 0 {
            return Svc::MicFailed;
        }
        self.flush(api);
        if self.stopping && self.pending == 0 {
            if self.len > 0 {
                // последний, короткий блок: добиваем тишиной
                self.samples[self.len..BLOCK_SAMPLES].fill(0);
                self.len = BLOCK_SAMPLES;
                self.flush(api);
            }
            if self.pending == 0 && self.len == 0 {
                return Svc::Drained;
            }
        }
        Svc::Run
    }

    fn flush(&mut self, api: &Api) {
        loop {
            if self.pending == 0 {
                if self.len < BLOCK_SAMPLES {
                    return;
                }
                self.msg[4] = self.seq;
                let n = adpcm::encode_block(&mut self.state, &self.samples[..BLOCK_SAMPLES], &mut self.msg[HEADER..]);
                debug_assert_eq!(n, BLOCK_BYTES);
                self.samples.copy_within(BLOCK_SAMPLES..self.len, 0);
                self.len -= BLOCK_SAMPLES;
                self.pending = HEADER + n;
            }
            if api.send(&self.msg[..self.pending]) < 0 {
                return; // outbox полон: тот же кадр уйдёт в следующий раз
            }
            self.pending = 0;
            self.seq = self.seq.wrapping_add(1);
        }
    }
}
