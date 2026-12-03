use proptest::prelude::*;
use proptest::test_runner::{Config, RngSeed};

use super::{BACKGROUND, DOT, Error, MAX_DOTS, MAX_SIDE, MIN_WIDTH, Size, draw};

fn render(width: u32, height: u32, dots: usize) -> Vec<u32> {
    let size = Size::new(width, height).unwrap();
    let mut out = vec![0; size.pixels()];
    draw(size, dots, &mut out).unwrap();
    out
}

fn lit(pixels: &[u32]) -> usize {
    pixels.iter().filter(|p| **p == DOT).count()
}

#[test]
fn req_trust_001_sizes_and_buffers_are_validated() {
    assert_eq!(Size::new(MIN_WIDTH - 1, 8), Err(Error::BadSize));
    assert_eq!(Size::new(8, 0), Err(Error::BadSize));
    assert_eq!(Size::new(MAX_SIDE + 1, 8), Err(Error::BadSize));
    assert_eq!(Size::new(MIN_WIDTH, 0), Err(Error::BadSize));
    assert_eq!(Size::new(MIN_WIDTH, MAX_SIDE + 1), Err(Error::BadSize));
    let size = Size::new(MIN_WIDTH, 1).unwrap();
    assert_eq!(draw(size, 1, &mut [0; 62]), Err(Error::BadBuffer));
}

#[test]
fn req_trust_001_one_dot_per_character_up_to_the_cap() {
    let empty = render(640, 480, 0);
    assert!(empty.iter().all(|p| *p == BACKGROUND));
    let one = lit(&render(640, 480, 1));
    assert!(one > 0);
    for dots in 1..=MAX_DOTS as usize {
        assert_eq!(lit(&render(640, 480, dots)), one * dots);
    }
    assert_eq!(
        render(640, 480, MAX_DOTS as usize + 500),
        render(640, 480, MAX_DOTS as usize)
    );
}

#[test]
fn req_trust_001_the_narrowest_buffer_shows_every_dot() {
    let full = lit(&render(MIN_WIDTH, 8, MAX_DOTS as usize));
    assert_eq!(full, MAX_DOTS as usize);
    assert_eq!(lit(&render(MIN_WIDTH, 8, MAX_DOTS as usize - 1)), full - 1);
}

// The dots are separate: every dot is followed by a background gap.
fn runs(pixels: &[u32], width: usize) -> Vec<usize> {
    let row = pixels
        .chunks(width)
        .find(|row| row.contains(&DOT))
        .unwrap_or_default();
    let mut out = Vec::new();
    let mut len = 0;
    for p in row.iter().chain(&[BACKGROUND]) {
        if *p == DOT {
            len += 1;
        } else if len > 0 {
            out.push(std::mem::take(&mut len));
        }
    }
    out
}

#[test]
fn req_trust_001_dots_stay_separate() {
    for (width, height) in [(MIN_WIDTH, 8), (640, 480)] {
        let pixels = render(width, height, MAX_DOTS as usize);
        let runs = runs(&pixels, width as usize);
        assert_eq!(runs.len(), MAX_DOTS as usize);
        assert!(runs.iter().all(|r| *r == runs[0]));
    }
}

#[test]
fn req_trust_001_a_one_row_buffer_shows_separate_dots() {
    let pixels = render(MIN_WIDTH, 1, 3);
    assert_eq!(runs(&pixels, MIN_WIDTH as usize), [1, 1, 1]);
}

#[test]
fn req_trust_001_dots_are_centered() {
    let pixels = render(640, 480, 3);
    let columns: Vec<usize> = (0..640).filter(|x| pixels[240 * 640 + x] == DOT).collect();
    // Centered up to the rounding of an odd margin.
    assert!((columns.first().unwrap() + columns.last().unwrap() + 1).abs_diff(640) <= 1);
}

proptest! {
    #![proptest_config(Config {
        rng_seed: RngSeed::Fixed(0x534b_4f52_5241_5354),
        ..Config::default()
    })]

    // No size draws outside its buffer, however small.
    #[test]
    fn req_trust_001_any_size_stays_in_bounds(w in MIN_WIDTH..200, h in 1u32..200, dots in 0usize..100) {
        let pixels = render(w, h, dots);
        prop_assert_eq!(pixels.len(), (w * h) as usize);
        prop_assert!(lit(&pixels) > 0 || dots == 0);
        // One separate dot per character, at most the cap; none for none.
        prop_assert_eq!(runs(&pixels, w as usize).len(), dots.min(MAX_DOTS as usize));
        prop_assert!(dots > 0 || pixels.iter().all(|p| *p == BACKGROUND));
    }
}
