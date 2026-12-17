#![cfg_attr(any(target_os = "none", wp2_sim), no_main, cfg_attr(target_os = "none", no_std))]

mod logic;

#[cfg(not(any(target_os = "none", wp2_sim)))]
fn main() {}

#[cfg(any(target_os = "none", wp2_sim))]
mod device {
    use crate::logic::{text_x, TEXT};
    use cmf_wp2_app::{Api, BUTTON, PAUSE, RESUME};
    use cmf_wp2_ui::{font, C, SIZE, Surface};

    cmf_wp2_app::entry!(main);
    cmf_wp2_app::app_icon!();

    const BLACK: u16 = 0x0000;
    const WHITE: u16 = 0xFFFF;

    fn render(screen: &mut impl Surface) {
        screen.rect(0, 0, SIZE, SIZE, BLACK);
        let x = text_x(font::width(TEXT));
        font::draw(screen, x, C - font::HEIGHT / 2, TEXT, WHITE);
    }

    fn draw(api: &Api) {
        let mut screen = api;
        render(&mut screen);
        api.show();
    }

    // true on RESUME, false on BUTTON
    fn paused(api: &Api) -> bool {
        loop {
            match api.event(u32::MAX).map(|e| e.kind) {
                Some(RESUME) => return true,
                Some(BUTTON) => return false,
                _ => {}
            }
        }
    }

    fn main(api: &'static Api) -> i32 {
        draw(api);
        loop {
            match api.event(u32::MAX).map(|e| e.kind) {
                Some(BUTTON) => return 0,
                Some(PAUSE) => {
                    if !paused(api) {
                        return 0;
                    }
                    draw(api); // the loader repaints on resume; this is cheap and keeps ours on top
                }
                Some(RESUME) => draw(api),
                _ => {}
            }
        }
    }
}
