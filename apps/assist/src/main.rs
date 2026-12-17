#![cfg_attr(any(target_os = "none", wp2_sim), no_main, cfg_attr(target_os = "none", no_std))]

mod font;
mod logic;
mod proto;
mod stream;

#[cfg(not(any(target_os = "none", wp2_sim)))]
fn main() {}

#[cfg(any(target_os = "none", wp2_sim))]
mod device {
    use crate::font;
    use crate::logic::{self, Answer};
    use crate::proto;
    use crate::stream::{Stream, Svc};
    use cmf_wp2_app::{Api, BUTTON, CROWN, PAUSE, RESUME, TOUCH_DOWN, TOUCH_UP};
    use cmf_wp2_ui::haptic::{self, Motor};
    use cmf_wp2_ui::{geom, Rgb, Surface, C, SIZE};

    cmf_wp2_app::entry!(main);
    cmf_wp2_app::app_icon!();

    // Большие буферы — в статике: стек потока всего 8 КиБ.
    static mut STREAM: Stream = Stream::new();
    static mut ANSWER: Answer = Answer::new();

    const BG: Rgb = Rgb(0, 0, 0);
    const TEXT: Rgb = Rgb(255, 255, 255);
    const MUTED: Rgb = Rgb(128, 128, 128);

    const TITLE_Y: i32 = 34;
    /// Область ответа: строки от ANSWER_Y0 с шагом ANSWER_STEP, ширина каждой — по хорде круга.
    const ANSWER_Y0: i32 = 100;
    const ANSWER_STEP: i32 = 25;
    const ANSWER_SLOTS: usize = 12;
    const ANSWER_MARGIN: i32 = 14;
    const HINT_Y: i32 = 420;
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
        let total = answer_total(ans.as_str());
        let max = logic::scroll_max(total, ANSWER_SLOTS);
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

    // ---------- отрисовка: только текст на чёрном фоне ----------

    fn centre_text(s: &mut impl Surface, y: i32, t: &str, c: u16) {
        font::centre(s, C, y, t, c);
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

    /// Ширина строки `line` ответа: по хорде круга на её высоте (верхние и нижние строки уже, середина шире).
    fn answer_width(line: usize) -> i32 {
        let y = ANSWER_Y0 + line as i32 * ANSWER_STEP;
        let (x0, x1) = geom::chord(y, y + font::HEIGHT, ANSWER_MARGIN);
        (x1 - x0).max(0)
    }

    fn answer_total(text: &str) -> usize {
        font::wrap_count(text, answer_width)
    }

    fn draw_answer(s: &mut impl Surface, ans: &Answer, scroll: usize) {
        let total = answer_total(ans.as_str());
        for i in 0..ANSWER_SLOTS {
            let Some((a, b)) = font::line_at(ans.as_str(), answer_width, scroll + i) else { break; };
            let line = &ans.as_str()[a..b];
            if line.is_empty() {
                continue;
            }
            font::centre(s, C, ANSWER_Y0 + i as i32 * ANSWER_STEP, line, TEXT.rgb565());
        }
        if total > ANSWER_SLOTS {
            centre_text(s, HINT_Y, "крутите коронку", MUTED.rgb565());
        }
    }

    fn draw(api: &Api, st: &State, ans: &Answer, now: u32) {
        let mut screen = api;
        let s = &mut screen;
        s.rect(0, 0, SIZE, SIZE, BG.rgb565());
        centre_text(s, TITLE_Y, "assist.", TEXT.rgb565());
        if st.have_welcome {
            let sub = if st.online { "облако" } else { "локально" };
            centre_text(s, TITLE_Y + 22, sub, MUTED.rgb565());
        }
        match st.screen {
            Screen::Connecting => {
                let mut b = [0u8; 32];
                let len = dots_buf("подключение", now, &mut b);
                if let Ok(t) = core::str::from_utf8(&b[..len]) {
                    centre_text(s, 182, t, TEXT.rgb565());
                }
                centre_text(s, 220, "откройте assist. на", MUTED.rgb565());
                centre_text(s, 246, "телефоне и включите", MUTED.rgb565());
                centre_text(s, 272, "«Связь с часами»", TEXT.rgb565());
            }
            Screen::Ready => {
                centre_text(s, 200, "зажмите экран", TEXT.rgb565());
                centre_text(s, 228, "и говорите", MUTED.rgb565());
            }
            Screen::Recording => {
                if st.phone_mic {
                    centre_text(s, 194, "говорите в телефон", TEXT.rgb565());
                } else {
                    centre_text(s, 194, "говорите", TEXT.rgb565());
                }
                centre_text(s, 232, "отпустите, чтобы", MUTED.rgb565());
                centre_text(s, 256, "завершить", MUTED.rgb565());
            }
            Screen::Processing => {
                let base = if st.stage == proto::STAGE_THINKING { "думаю" } else { "распознаю" };
                let mut b = [0u8; 32];
                let len = dots_buf(base, now, &mut b);
                if let Ok(t) = core::str::from_utf8(&b[..len]) {
                    centre_text(s, 208, t, TEXT.rgb565());
                }
            }
            Screen::Answer => {
                draw_answer(s, ans, st.scroll);
            }
            Screen::Error => {
                let msg = logic::error_text(st.error_code);
                let mut out = [""; 4];
                let n = font::wrap(msg, 340, &mut out);
                for i in 0..n {
                    centre_text(s, 166 + i as i32 * 26, out[i], TEXT.rgb565());
                }
                let hy = 166 + n as i32 * 26 + 16;
                centre_text(s, hy, "зажмите экран, чтобы", MUTED.rgb565());
                centre_text(s, hy + 24, "спросить снова", MUTED.rgb565());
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
