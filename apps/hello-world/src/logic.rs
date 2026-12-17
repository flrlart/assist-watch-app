//! Pure layout, no `Api`: `cargo test` runs this on the host.

/// The line shown on the watch.
pub const TEXT: &str = "hello, world";

/// Left x that centres a line `width` px wide on the 466 px screen.
pub fn text_x(width: i32) -> i32 {
    (cmf_wp2_ui::C - width / 2).max(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_line_fits_the_round_screen() {
        let w = cmf_wp2_ui::font::width(TEXT);
        let x = text_x(w);
        assert!(x > 0 && x + w < cmf_wp2_ui::SIZE);
    }

    #[test]
    fn a_line_is_centred() {
        assert_eq!(text_x(100) + 50, cmf_wp2_ui::C);
        assert_eq!(text_x(101), cmf_wp2_ui::C - 50);
    }
}
