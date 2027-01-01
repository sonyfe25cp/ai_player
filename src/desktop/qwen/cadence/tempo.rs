//! Small, pitch-preserving corrections for complete, short Mandarin replies.
//! A digit, acronym or English word can stand for several syllables, so never
//! infer their duration from the number of characters on screen.
use super::{RATE, SAMPLES_PER_MS};

pub(super) const TARGET_CPS: f32 = 4.1;

pub(super) fn syllables(text: &str, locale: &str) -> Option<usize> {
    // A Japanese label written entirely in kanji can look like Mandarin.
    if locale != "zh-CN" {
        return None;
    }
    let mut count = 0;
    for c in text.chars() {
        match c {
            '一'..='鿿' => count += 1,
            '，' | '。' | '！' | '？' | '、' | '：' | '；' | '“' | '”' | '《' | '》' | '…'
            | ',' | '.' | '!' | '?' | ':' | ';' => {}
            _ if c.is_whitespace() => {}
            _ => return None,
        }
    }
    (6..=36).contains(&count).then_some(count)
}

pub(super) fn adjust(pcm: Vec<u8>, syllables: usize) -> Vec<u8> {
    let duration = (pcm.len() / 2) as f32 / RATE as f32;
    let cps = syllables as f32 / duration;
    if !(2.0..=7.0).contains(&cps) || (3.9..=4.3).contains(&cps) {
        return pcm;
    }
    let scale = (cps / TARGET_CPS).clamp(0.88, 1.12);
    let samples: Vec<i16> = pcm
        .chunks_exact(2)
        .map(|v| i16::from_le_bytes([v[0], v[1]]))
        .collect();
    stretch(&samples, scale)
        .into_iter()
        .flat_map(i16::to_le_bytes)
        .collect()
}

// Waveform similarity overlap-add (WSOLA). Move intact sections of speech
// closer together or further apart. Find a matching phase before each splice
// so the voice keeps its original pitch at the same 24 kHz device rate.
fn stretch(input: &[i16], scale: f32) -> Vec<i16> {
    const HOP: usize = 24 * SAMPLES_PER_MS;
    const OVERLAP: usize = 12 * SAMPLES_PER_MS;
    const SEARCH: usize = 7 * SAMPLES_PER_MS;
    const WINDOW: usize = HOP + OVERLAP;
    let mut out = Vec::with_capacity((input.len() as f32 * scale) as usize + WINDOW);
    out.extend_from_slice(&input[..WINDOW]);
    loop {
        let pos = out.len() - OVERLAP;
        let center = (pos as f32 / scale).round() as usize;
        let previous = &out[pos..];
        let error = |start: usize| {
            previous
                .iter()
                .zip(&input[start..start + OVERLAP])
                .step_by(4)
                .map(|(&a, &b)| (i64::from(a) - i64::from(b)).pow(2))
                .sum::<i64>()
        };
        let start = (center - SEARCH..=center + SEARCH)
            .min_by_key(|&at| (error(at), at.abs_diff(center)))
            .unwrap();
        for i in 0..OVERLAP {
            let a = i32::from(out[pos + i]);
            let b = i32::from(input[start + i]);
            out[pos + i] = (a + (b - a) * i as i32 / OVERLAP as i32) as i16;
        }
        let next = ((pos + HOP) as f32 / scale).round() as usize;
        if next + SEARCH + WINDOW >= input.len() {
            out.extend_from_slice(&input[start + OVERLAP..]);
            return out;
        }
        out.extend_from_slice(&input[start + OVERLAP..start + WINDOW]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_estimate_simple_mandarin() {
        assert_eq!(syllables("先别急，咱们看看任务日志。", "zh-CN"), Some(11));
        assert_eq!(syllables("任務情報確認", "ja-JP"), None);
        for skip in [
            "好的！",
            "你现在的等级是35级。",
            "按一下 Tab 选择目标。",
            &"字".repeat(37),
        ] {
            assert_eq!(syllables(skip, "zh-CN"), None);
        }
    }

    #[test]
    fn timing_changes_keep_the_pitch_and_both_ends() {
        let tone: Vec<_> = (0..RATE * 2)
            .map(|i| {
                (8000.0 * (std::f32::consts::TAU * 220.0 * i as f32 / RATE as f32).sin()) as i16
            })
            .collect();
        let pcm: Vec<u8> = tone.iter().copied().flat_map(i16::to_le_bytes).collect();
        assert_eq!(adjust(pcm.clone(), 8), pcm);
        for (n, scale) in [(6, 0.88), (11, 1.12)] {
            let data = adjust(pcm.clone(), n);
            assert!((data.len() as f32 / pcm.len() as f32 - scale).abs() < 0.01);
            assert!(data.starts_with(&pcm[..200]) && data.ends_with(&pcm[pcm.len() - 200..]));
            let samples: Vec<_> = data
                .chunks_exact(2)
                .map(|p| i16::from_le_bytes([p[0], p[1]]))
                .collect();
            let cycles = samples.windows(2).filter(|p| p[0] <= 0 && p[1] > 0).count();
            let hz = cycles as f32 * RATE as f32 / samples.len() as f32;
            assert!((hz - 220.0).abs() < 1.0, "measured {hz} Hz");
        }
    }
}
