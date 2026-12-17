#![cfg_attr(any(target_os = "none", wp2_sim), no_main, cfg_attr(target_os = "none", no_std))]

mod logic;
mod proto;
mod stream;

#[cfg(not(any(target_os = "none", wp2_sim)))]
fn main() {}

#[cfg(any(target_os = "none", wp2_sim))]
mod device {
    use crate::logic::{self, Answer};
    use crate::proto;
    use crate::stream::{Stream, Svc};
    use cmf_wp2_app::{Api, BUTTON, CROWN, PAUSE, RESUME, TOUCH_DOWN, TOUCH_UP};
    use cmf_wp2_ui::haptic::{self, Motor};
    use cmf_wp2_ui::{draw, geom, text, Rgb, Surface, C, CHAR, SIZE};

    cmf_wp2_app::entry!(main);
    cmf_wp2_app::app_icon!();

    // Большие буферы — в статике: стек потока всего 8 КиБ.
    static mut STREAM: Stream = Stream::new();
    static mut ANSWER: Answer = Answer::new();

    const BG: Rgb = Rgb(8, 10, 14);
    const CARD: Rgb = Rgb(18, 22, 30);
    const CARD_ACTIVE: Rgb = Rgb(19, 31, 43);
    const OUTLINE: Rgb = Rgb(52, 62, 78);
    const OUTLINE_ACTIVE: Rgb = Rgb(84, 190, 240);
    const OUTLINE_ERROR: Rgb = Rgb(214, 96, 96);
    const TEXT: Rgb = Rgb(238, 242, 248);
    const MUTED: Rgb = Rgb(146, 160, 178);
    const ACCENT: Rgb = Rgb(96, 202, 255);
    const ERROR_TEXT: Rgb = Rgb(255, 160, 150);

    const TITLE_Y: i32 = 46;
    const SLOT_Y0: i32 = 120;
    const SLOT_STEP: i32 = 27;
    const SLOT_DY: i32 = 5;
    const SLOTS: usize = 10;
    const ANIM_MS: u32 = 350;

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Screen {
        Connecting,
        Ready,
        Recording,
        Processing,
        Answer,
        Error,
    }

    struct State {
        screen: Screen,
        online: bool,
        have_welcome: bool,
        /// Номер текущего (или последнего) запроса; 0 — запроса не было.
        cur_req: u16,
        hold_down: Option<u32>,
        rec_start: u32,
        /// Запись идёт с микрофона телефона.
        phone_mic: bool,
        /// Палец отпущен, досылаем остаток аудио.
        releasing: bool,
        stage: u8,
        ans_active: bool,
        ans_seq: u8,
        scroll: usize,
        error_code: u8,
        next_hello: u32,
        /// После RESUME ждём, что телефон пришлёт STAGE или ответ заново.
        snapshot_pending: bool,
        snapshot_deadline: u32,
        /// Ответ переотправлен телефоном после RESUME: не пищим DONE второй раз.
        restoring: bool,
        anim_phase: u32,
        screen_on: bool,
    }

    impl State {
        const fn new(now: u32) -> State {
            State {
                screen: Screen::Connecting,
                online: false,
                have_welcome: false,
                cur_req: 0,
                hold_down: None,
                rec_start: 0,
                phone_mic: false,
                releasing: false,
                stage: proto::STAGE_RECOGNIZING,
                ans_active: false,
                ans_seq: 0,
                scroll: 0,
                error_code: 0,
                next_hello: now.wrapping_add(logic::HELLO_RETRY_MS),
                snapshot_pending: false,
                snapshot_deadline: 0,
                restoring: false,
                anim_phase: 0,
                screen_on: false,
            }
        }
    }

    /// Очередь маленьких управляющих кадров (HELLO, REC_START, REC_END, CANCEL, ACK, MIC_FAIL).
    /// Повторяет отправку, пока outbox часов не примет кадр.
    const QN: usize = 8;
    const QMAX: usize = 16;

    struct Outq {
        frames: [[u8; QMAX]; QN],
        lens: [u8; QN],
        head: usize,
        count: usize,
    }

    impl Outq {
        const fn new() -> Outq {
            Outq { frames: [[0; QMAX]; QN], lens: [0; QN], head: 0, count: 0 }
        }

        fn is_empty(&self) -> bool {
            self.count == 0
        }

        fn clear(&mut self) {
            self.head = 0;
            self.count = 0;
        }

        fn push(&mut self, f: &[u8]) -> bool {
            if self.count >= QN || f.len() > QMAX {
                return false;
            }
            let idx = (self.head + self.count) % QN;
            self.frames[idx][..f.len()].copy_from_slice(f);
            self.lens[idx] = f.len() as u8;
            self.count += 1;
            true
        }

        /// Отправляет, пока api.send принимает. true — очередь опустела.
        fn flush(&mut self, api: &Api) -> bool {
            while self.count > 0 {
                let idx = self.head;
                let n = self.lens[idx] as usize;
                if api.send(&self.frames[idx][..n]) < 0 {
                    return false;
                }
                self.head = (self.head + 1) % QN;
                self.count -= 1;
            }
            true
        }
    }

    fn passed(now: u32, at: u32) -> bool {
        (now.wrapping_sub(at) as i32) >= 0
    }

    fn until(now: u32, at: u32) -> u32 {
        let d = at.wrapping_sub(now) as i32;
        if d <= 0 { 0 } else { d as u32 }
    }

    /// true on RESUME, false on BUTTON
    fn paused(api: &Api) -> bool {
        loop {
            match api.event(u32::MAX).map(|e| e.kind) {
                Some(RESUME) => return true,
                Some(BUTTON) => return false,
                _ => {}
            }
        }
    }

    fn begin_recording(
        api: &Api,
        st: &mut State,
        stream: &mut Stream,
        ans: &mut Answer,
        outq: &mut Outq,
        motor: &mut Motor,
        now: u32,
    ) {
        st.hold_down = None;
        st.cur_req = logic::next_req(st.cur_req);
        ans.clear();
        st.ans_active = false;
        st.ans_seq = 0;
        st.scroll = 0;
        st.restoring = false;
        st.phone_mic = false;
        st.releasing = false;
        st.snapshot_pending = false;
        st.rec_start = now;
        st.screen = Screen::Recording;
        motor.play(haptic::TICK);
        outq.push(&proto::rec_start(st.cur_req));
        if !stream.start(api, st.cur_req) {
            st.phone_mic = true;
            outq.push(&proto::mic_fail(st.cur_req));
        }
    }

    fn enter_processing(st: &mut State) {
        st.screen = Screen::Processing;
        st.stage = proto::STAGE_RECOGNIZING;
        st.releasing = false;
        st.phone_mic = false;
        st.hold_down = None;
        st.restoring = false;
        st.ans_active = false;
        st.ans_seq = 0;
    }

    /// Палец отпущен (или вышло 60 с).
    fn begin_release(st: &mut State, stream: &mut Stream, outq: &mut Outq, motor: &mut Motor) {
        st.releasing = true;
        motor.play(haptic::TICK);
        if stream.running() {
            // service() досервирует остаток и вернёт Drained
            stream.request_stop();
        } else {
            outq.push(&proto::rec_end(st.cur_req, 0));
            enter_processing(st);
        }
    }

    fn on_crown(st: &mut State, ans: &Answer, delta: i16) -> bool {
        if st.screen != Screen::Answer || delta == 0 {
            return false;
        }
        let cells = answer_cells();
        let total = logic::wrap_count(ans.as_str(), cells);
        let max = logic::scroll_max(total, SLOTS);
        let cur = st.scroll.min(max);
        let next = if delta > 0 { (cur + 1).min(max) } else { cur.saturating_sub(1) };
        if next != st.scroll {
            st.scroll = next;
            true
        } else {
            false
        }
    }

    fn sync_screen(api: &Api, st: &mut State) {
        let want = matches!(st.screen, Screen::Recording | Screen::Processing);
        if want != st.screen_on {
            st.screen_on = want;
            api.keep_screen_on(want);
        }
    }

    fn wait_ms(st: &State, now: u32, stream_running: bool, motor: &Motor) -> u32 {
        let mut w = match st.screen {
            Screen::Recording => {
                if stream_running { logic::TICK_MS } else { 50 }
            }
            Screen::Processing => 100,
            Screen::Connecting => 100,
            _ => 500,
        };
        if let Some(t) = st.hold_down {
            w = w.min(until(now, t.wrapping_add(logic::HOLD_MS)));
        }
        if st.screen == Screen::Connecting {
            w = w.min(until(now, st.next_hello));
        }
        if st.snapshot_pending {
            w = w.min(until(now, st.snapshot_deadline));
        }
        if let Some(mw) = motor.wait() {
            w = w.min(mw);
        }
        w
    }

    /// Забирает все сообщения телефона. true — экран стоит перерисовать.
    fn poll_messages(
        api: &Api,
        st: &mut State,
        stream: &mut Stream,
        ans: &mut Answer,
        outq: &mut Outq,
        motor: &mut Motor,
    ) -> bool {
        let mut changed = false;
        let mut buf = [0u8; 256];
        loop {
            let Some(m) = api.recv(&mut buf) else { break; };
            match proto::parse(m) {
                Some(proto::In::Welcome { ver, online }) => {
                    if ver == proto::VERSION {
                        let first = !st.have_welcome;
                        let connecting = st.screen == Screen::Connecting;
                        st.online = online;
                        st.have_welcome = true;
                        if connecting {
                            st.screen = Screen::Ready;
                            st.hold_down = None;
                            changed = true;
                        } else if first {
                            changed = true;
                        }
                    }
                }
                Some(proto::In::Stage { req, stage })
                    if req != 0 && req == st.cur_req && st.screen == Screen::Processing =>
                {
                    st.snapshot_pending = false;
                    if st.stage != stage {
                        st.stage = stage;
                        changed = true;
                    }
                }
                Some(proto::In::UsePhoneMic { req })
                    if req != 0
                        && req == st.cur_req
                        && st.screen == Screen::Recording
                        && !st.releasing =>
                {
                    if stream.running() {
                        stream.close(api);
                    }
                    if !st.phone_mic {
                        st.phone_mic = true;
                        changed = true;
                    }
                }
                Some(proto::In::AnsBegin { req })
                    if req != 0
                        && req == st.cur_req
                        && matches!(st.screen, Screen::Processing | Screen::Answer) =>
                {
                    let was_answer = st.screen == Screen::Answer;
                    ans.clear();
                    st.ans_active = true;
                    st.ans_seq = 0;
                    st.restoring = was_answer;
                    st.screen = Screen::Processing;
                    st.stage = proto::STAGE_THINKING;
                    st.phone_mic = false;
                    st.releasing = false;
                    st.hold_down = None;
                    st.snapshot_pending = false;
                    changed = true;
                }
                Some(proto::In::AnsChunk { req, seq, text })
                    if req != 0
                        && req == st.cur_req
                        && st.ans_active
                        && matches!(st.screen, Screen::Processing | Screen::Answer) =>
                {
                    if seq == st.ans_seq {
                        ans.push(text);
                        st.ans_seq = st.ans_seq.wrapping_add(1);
                    }
                    outq.push(&proto::ack(seq));
                    st.snapshot_pending = false;
                }
                Some(proto::In::AnsEnd { req })
                    if req != 0
                        && req == st.cur_req
                        && st.ans_active
                        && matches!(st.screen, Screen::Processing | Screen::Answer) =>
                {
                    st.ans_active = false;
                    st.screen = Screen::Answer;
                    st.scroll = 0;
                    st.hold_down = None;
                    st.snapshot_pending = false;
                    let buzz = !st.restoring;
                    st.restoring = false;
                    if buzz {
                        motor.play(haptic::DONE);
                    }
                    changed = true;
                }
                Some(proto::In::Err { req, code })
                    if req != 0
                        && req == st.cur_req
                        && matches!(st.screen, Screen::Recording | Screen::Processing | Screen::Answer) =>
                {
                    if stream.running() {
                        stream.close(api);
                    }
                    st.releasing = false;
                    st.phone_mic = false;
                    st.ans_active = false;
                    st.snapshot_pending = false;
                    st.restoring = false;
                    st.hold_down = None;
                    st.error_code = code;
                    st.screen = Screen::Error;
                    motor.play(haptic::DOUBLE);
                    changed = true;
                }
                _ => {}
            }
        }
        changed
    }

    // ---------- отрисовка ----------

    fn card(s: &mut impl Surface, x: i32, y: i32, w: i32, h: i32, r: i32, outline: Rgb, fill: Rgb) {
        draw::rrect(s, x, y, w, h, r, outline, BG);
        draw::rrect(s, x + 2, y + 2, w - 4, h - 4, r - 2, fill, outline);
    }

    fn centre_text(s: &mut impl Surface, y: i32, t: &str, c: u16) {
        let w = text::width(t);
        s.text(C - w / 2, y, t, c);
    }

    fn dots_buf(base: &str, now: u32, buf: &mut [u8; 32]) -> usize {
        let b = base.as_bytes();
        let n = b.len().min(28);
        buf[..n].copy_from_slice(&b[..n]);
        let k = ((now / ANIM_MS) % 4) as usize;
        for i in 0..k {
            buf[n + i] = b'.';
        }
        n + k
    }

    /// Рисует абзац, перенесённый по `cells` символов; возвращает число строк.
    fn draw_para(
        s: &mut impl Surface,
        txt: &str,
        y0: i32,
        line_h: i32,
        cells: usize,
        c: u16,
        max_lines: usize,
    ) -> usize {
        let mut n = 0;
        for i in 0..max_lines {
            let Some((a, b)) = logic::line_at(txt, cells, i) else { break; };
            let line = &txt[a..b];
            if !line.is_empty() {
                let w = text::width(line);
                s.text(C - w / 2, y0 + i as i32 * line_h, line, c);
            }
            n += 1;
        }
        n
    }

    /// Ширина строки ответа: минимальная по всем десяти слотам, чтобы текст не вылезал за круг.
    fn answer_cells() -> usize {
        let mut min = usize::MAX;
        for i in 0..SLOTS {
            let y = SLOT_Y0 + i as i32 * SLOT_STEP + SLOT_DY;
            let (_, cells) = geom::text_box(y, 22);
            if cells < min {
                min = cells;
            }
        }
        if min == usize::MAX || min == 0 { 1 } else { min }
    }

    fn draw_answer(s: &mut impl Surface, ans: &Answer, scroll: usize) {
        let cells = answer_cells();
        let total = logic::wrap_count(ans.as_str(), cells);
        let visible = SLOTS;
        if total > visible {
            let thumb = ((visible * visible) / total).clamp(1, visible);
            let max_scroll = total - visible;
            let sc = scroll.min(max_scroll);
            let start = (sc * (visible - thumb)) / max_scroll.max(1);
            for i in 0..visible {
                if i >= start && i < start + thumb {
                    let y = SLOT_Y0 + i as i32 * SLOT_STEP;
                    let mid = y + SLOT_DY + CHAR / 2;
                    let x = C + geom::half(mid) - 10;
                    s.rect(x, y + 1, 3, SLOT_STEP - 3, ACCENT.rgb565());
                }
            }
        }
        for i in 0..visible {
            let Some((a, b)) = logic::line_at(ans.as_str(), cells, scroll + i) else { break; };
            let line = &ans.as_str()[a..b];
            if line.is_empty() {
                continue;
            }
            let y = SLOT_Y0 + i as i32 * SLOT_STEP + SLOT_DY;
            let w = text::width(line);
            s.text(C - w / 2, y, line, TEXT.rgb565());
        }
        if total > visible {
            centre_text(s, 404, "крутите коронку", MUTED.rgb565());
        }
    }

    fn draw(api: &Api, st: &State, ans: &Answer, now: u32) {
        let mut screen = api;
        let s = &mut screen;
        s.rect(0, 0, SIZE, SIZE, BG.rgb565());
        centre_text(s, TITLE_Y, "assist.", TEXT.rgb565());
        if st.have_welcome {
            let (sub, col) = if st.online { ("облако", ACCENT) } else { ("локально", MUTED) };
            centre_text(s, TITLE_Y + 24, sub, col.rgb565());
        }
        match st.screen {
            Screen::Connecting => {
                card(s, 50, 146, 366, 182, 34, OUTLINE, CARD);
                let mut b = [0u8; 32];
                let len = dots_buf("подключение", now, &mut b);
                if let Ok(t) = core::str::from_utf8(&b[..len]) {
                    centre_text(s, 168, t, ACCENT.rgb565());
                }
                centre_text(s, 204, "откройте assist. на", MUTED.rgb565());
                centre_text(s, 228, "телефоне и включите", MUTED.rgb565());
                centre_text(s, 252, "\"Связь с часами\"", TEXT.rgb565());
            }
            Screen::Ready => {
                card(s, 76, 164, 314, 140, 34, OUTLINE, CARD);
                centre_text(s, 202, "зажмите экран", TEXT.rgb565());
                centre_text(s, 234, "и говорите", MUTED.rgb565());
            }
            Screen::Recording => {
                card(s, 60, 150, 346, 172, 34, OUTLINE_ACTIVE, CARD_ACTIVE);
                if st.phone_mic {
                    centre_text(s, 194, "говорите в телефон", TEXT.rgb565());
                } else {
                    centre_text(s, 194, "говорите...", TEXT.rgb565());
                }
                centre_text(s, 230, "отпустите, чтобы", MUTED.rgb565());
                centre_text(s, 254, "завершить", MUTED.rgb565());
            }
            Screen::Processing => {
                card(s, 60, 164, 346, 140, 34, OUTLINE_ACTIVE, CARD);
                let base = if st.stage == proto::STAGE_THINKING { "думаю" } else { "распознаю" };
                let mut b = [0u8; 32];
                let len = dots_buf(base, now, &mut b);
                if let Ok(t) = core::str::from_utf8(&b[..len]) {
                    centre_text(s, 218, t, TEXT.rgb565());
                }
            }
            Screen::Answer => {
                draw_answer(s, ans, st.scroll);
            }
            Screen::Error => {
                card(s, 52, 148, 362, 186, 34, OUTLINE_ERROR, CARD);
                let msg = logic::error_text(st.error_code);
                draw_para(s, msg, 176, 26, 21, ERROR_TEXT.rgb565(), 3);
                centre_text(s, 258, "зажмите экран, чтобы", MUTED.rgb565());
                centre_text(s, 284, "спросить снова", MUTED.rgb565());
            }
        }
        api.show();
    }

    // ---------- главный цикл ----------

    fn main(api: &'static Api) -> i32 {
        let stream = unsafe { &mut *core::ptr::addr_of_mut!(STREAM) };
        let ans = unsafe { &mut *core::ptr::addr_of_mut!(ANSWER) };
        let mut motor = Motor::new(api);
        let mut outq = Outq::new();
        let launch = api.now() | 1;
        let now0 = api.now();
        let mut st = State::new(now0);
        outq.push(&proto::hello(launch));
        let mut dirty = true;

        loop {
            // сообщения телефона
            if poll_messages(api, &mut st, stream, ans, &mut outq, &mut motor) {
                dirty = true;
            }

            let now = api.now();

            // анимация точек в «подключение…» и «думаю…»
            let phase = (now / ANIM_MS) % 4;
            if matches!(st.screen, Screen::Connecting | Screen::Processing) && phase != st.anim_phase {
                st.anim_phase = phase;
                dirty = true;
            }

            // HELLO, пока телефон не ответил WELCOME
            if st.screen == Screen::Connecting && passed(now, st.next_hello) {
                if outq.is_empty() {
                    outq.push(&proto::hello(launch));
                }
                st.next_hello = now.wrapping_add(logic::HELLO_RETRY_MS);
            }

            // удержание экрана дошло до 600 мс
            if matches!(st.screen, Screen::Ready | Screen::Answer | Screen::Error) {
                if let Some(t) = st.hold_down {
                    if passed(now, t.wrapping_add(logic::HOLD_MS)) {
                        begin_recording(api, &mut st, stream, ans, &mut outq, &mut motor, now);
                        dirty = true;
                    }
                }
            }

            // 60 секунд — предел записи
            if st.screen == Screen::Recording
                && !st.releasing
                && passed(now, st.rec_start.wrapping_add(logic::MAX_REC_MS))
            {
                begin_release(&mut st, stream, &mut outq, &mut motor);
                dirty = true;
            }

            // телефон ничего не переслал после RESUME — возвращаемся в готовность
            if st.snapshot_pending && passed(now, st.snapshot_deadline) {
                st.snapshot_pending = false;
                if matches!(st.screen, Screen::Processing | Screen::Answer) {
                    st.screen = Screen::Ready;
                    st.cur_req = 0;
                    st.ans_active = false;
                    st.restoring = false;
                    st.scroll = 0;
                    st.stage = proto::STAGE_RECOGNIZING;
                    ans.clear();
                    dirty = true;
                }
            }

            // управляющие кадры, затем микрофон
            outq.flush(api);
            if st.screen == Screen::Recording {
                match stream.service(api) {
                    Svc::Run => {}
                    Svc::Drained => {
                        outq.push(&proto::rec_end(st.cur_req, stream.end_seq()));
                        stream.close(api);
                        enter_processing(&mut st);
                        dirty = true;
                    }
                    Svc::MicFailed => {
                        stream.close(api);
                        outq.push(&proto::mic_fail(st.cur_req));
                        if !st.phone_mic {
                            st.phone_mic = true;
                            dirty = true;
                        }
                    }
                }
            }
            outq.flush(api);

            motor.update();
            sync_screen(api, &mut st);

            if dirty {
                draw(api, &st, &*ans, now);
                dirty = false;
            }

            let now = api.now();
            let wait = wait_ms(&st, now, stream.running(), &motor);
            let Some(e) = api.event(wait) else { continue; };
            let now = api.now();

            match e.kind {
                TOUCH_DOWN => {
                    if matches!(st.screen, Screen::Ready | Screen::Answer | Screen::Error)
                        && st.hold_down.is_none()
                    {
                        st.hold_down = Some(now);
                    }
                }
                TOUCH_UP => {
                    st.hold_down = None;
                    if st.screen == Screen::Recording && !st.releasing {
                        begin_release(&mut st, stream, &mut outq, &mut motor);
                        dirty = true;
                    }
                }
                CROWN => {
                    if on_crown(&mut st, &*ans, e.delta) {
                        dirty = true;
                    }
                }
                BUTTON => {
                    // штатный выход (свайп вправо / нажатие короны)
                    if matches!(st.screen, Screen::Recording | Screen::Processing) && st.cur_req != 0 {
                        let f = proto::cancel(st.cur_req);
                        let _ = api.send(&f);
                    }
                    stream.close(api);
                    motor.off();
                    api.keep_screen_on(false);
                    return 0;
                }
                PAUSE => {
                    motor.off();
                    st.hold_down = None;
                    if st.screen == Screen::Recording {
                        if st.cur_req != 0 {
                            let f = proto::cancel(st.cur_req);
                            let _ = api.send(&f);
                        }
                        stream.close(api);
                        st.releasing = false;
                        st.phone_mic = false;
                        st.cur_req = 0;
                        st.screen = Screen::Connecting;
                    }
                    st.snapshot_pending = false;
                    outq.clear();
                    api.keep_screen_on(false);
                    st.screen_on = false;
                    if !paused(api) {
                        stream.close(api);
                        motor.off();
                        api.keep_screen_on(false);
                        return 0;
                    }
                    let now = api.now();
                    outq.push(&proto::hello(launch));
                    st.next_hello = now.wrapping_add(logic::HELLO_RETRY_MS);
                    if matches!(st.screen, Screen::Processing | Screen::Answer) {
                        st.snapshot_pending = true;
                        st.snapshot_deadline = now.wrapping_add(logic::SNAPSHOT_MS);
                    }
                    dirty = true;
                }
                _ => {}
            }
        }
    }
}
