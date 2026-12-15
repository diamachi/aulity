//! Equalizer DSP, built-in presets, and EqualizerAPO `ParametricEQ.txt` parser.
//!
//! Processing runs in real time with preallocated biquad pairs and no heap allocations.

use std::f32::consts::{FRAC_1_SQRT_2, PI};

use crate::{
    format::{CHANNELS, SAMPLE_RATE},
    mixer::soft_limit,
};

/// ISO 10-band octave center frequencies for the graphic EQ view.
pub const GRAPHIC_BAND_FREQS: [f32; 10] = [
    31.0, 62.0, 125.0, 250.0, 500.0, 1_000.0, 2_000.0, 4_000.0, 8_000.0, 16_000.0,
];

/// Maximum number of biquad bands in a real-time [`EqChain`].
pub const MAX_EQ_BANDS: usize = 32;

/// RBJ biquad filter in transposed direct form II.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Biquad {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    z1: f32,
    z2: f32,
}

impl Biquad {
    const fn identity() -> Self {
        Self {
            b0: 1.0,
            b1: 0.0,
            b2: 0.0,
            a1: 0.0,
            a2: 0.0,
            z1: 0.0,
            z2: 0.0,
        }
    }
    pub(crate) fn highpass(frequency: f32, sample_rate: f32) -> Self {
        let omega = clamped_omega(frequency, sample_rate);
        let (sin, cos) = omega.sin_cos();
        let alpha = sin / (2.0 * FRAC_1_SQRT_2);
        let a0 = 1.0 + alpha;

        Self {
            b0: ((1.0 + cos) / 2.0) / a0,
            b1: (-(1.0 + cos)) / a0,
            b2: ((1.0 + cos) / 2.0) / a0,
            a1: (-2.0 * cos) / a0,
            a2: (1.0 - alpha) / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    pub(crate) fn peaking(frequency: f32, gain_db: f32, q: f32, sample_rate: f32) -> Self {
        let omega = clamped_omega(frequency, sample_rate);
        let (sin, cos) = omega.sin_cos();
        let q = q.max(0.1);
        let a = 10.0_f32.powf(gain_db / 40.0);
        let alpha = sin / (2.0 * q);
        let a0 = 1.0 + alpha / a;

        Self {
            b0: (1.0 + alpha * a) / a0,
            b1: (-2.0 * cos) / a0,
            b2: (1.0 - alpha * a) / a0,
            a1: (-2.0 * cos) / a0,
            a2: (1.0 - alpha / a) / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    pub(crate) fn low_shelf(frequency: f32, gain_db: f32, q: f32, sample_rate: f32) -> Self {
        let omega = clamped_omega(frequency, sample_rate);
        let (sin, cos) = omega.sin_cos();
        let q = q.max(0.1);
        let a = 10.0_f32.powf(gain_db / 40.0);
        let alpha = sin / (2.0 * q);
        let two_sqrt_a_alpha = 2.0 * a.sqrt() * alpha;
        let a0 = (a + 1.0) + (a - 1.0) * cos + two_sqrt_a_alpha;

        Self {
            b0: (a * ((a + 1.0) - (a - 1.0) * cos + two_sqrt_a_alpha)) / a0,
            b1: (2.0 * a * ((a - 1.0) - (a + 1.0) * cos)) / a0,
            b2: (a * ((a + 1.0) - (a - 1.0) * cos - two_sqrt_a_alpha)) / a0,
            a1: (-2.0 * ((a - 1.0) + (a + 1.0) * cos)) / a0,
            a2: ((a + 1.0) + (a - 1.0) * cos - two_sqrt_a_alpha) / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    pub(crate) fn high_shelf(frequency: f32, gain_db: f32, q: f32, sample_rate: f32) -> Self {
        let omega = clamped_omega(frequency, sample_rate);
        let (sin, cos) = omega.sin_cos();
        let q = q.max(0.1);
        let a = 10.0_f32.powf(gain_db / 40.0);
        let alpha = sin / (2.0 * q);
        let two_sqrt_a_alpha = 2.0 * a.sqrt() * alpha;
        let a0 = (a + 1.0) - (a - 1.0) * cos + two_sqrt_a_alpha;

        Self {
            b0: (a * ((a + 1.0) + (a - 1.0) * cos + two_sqrt_a_alpha)) / a0,
            b1: (-2.0 * a * ((a - 1.0) + (a + 1.0) * cos)) / a0,
            b2: (a * ((a + 1.0) + (a - 1.0) * cos - two_sqrt_a_alpha)) / a0,
            a1: (2.0 * ((a - 1.0) - (a + 1.0) * cos)) / a0,
            a2: ((a + 1.0) - (a - 1.0) * cos - two_sqrt_a_alpha) / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    pub(crate) fn process(&mut self, input: f32) -> f32 {
        let output = self.b0 * input + self.z1;
        self.z1 = self.b1 * input - self.a1 * output + self.z2;
        self.z2 = self.b2 * input - self.a2 * output;
        output
    }

    /// Evaluates the steady-state magnitude response in dB at `frequency` Hz.
    pub(crate) fn magnitude_db(&self, frequency: f32, sample_rate: f32) -> f32 {
        let omega = clamped_omega(frequency, sample_rate);
        let (sin_w, cos_w) = omega.sin_cos();
        let (sin_2w, cos_2w) = (2.0 * omega).sin_cos();

        let num_re = self.b0 + self.b1 * cos_w + self.b2 * cos_2w;
        let num_im = -(self.b1 * sin_w + self.b2 * sin_2w);
        let den_re = 1.0 + self.a1 * cos_w + self.a2 * cos_2w;
        let den_im = -(self.a1 * sin_w + self.a2 * sin_2w);

        let num_sq = num_re * num_re + num_im * num_im;
        let den_sq = (den_re * den_re + den_im * den_im).max(1e-12);
        10.0 * (num_sq / den_sq).max(1e-12).log10()
    }
}

fn clamped_omega(frequency: f32, sample_rate: f32) -> f32 {
    let rate = sample_rate.max(8_000.0);
    let freq = frequency.clamp(10.0, rate * 0.45);
    2.0 * PI * freq / rate
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EqFilterType {
    Peaking,
    LowShelf,
    HighShelf,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EqBand {
    pub filter_type: EqFilterType,
    pub freq_hz: f32,
    pub gain_db: f32,
    pub q: f32,
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EqProfile {
    pub name: String,
    pub preamp_db: f32,
    pub auto_preamp: bool,
    pub bypass: bool,
    pub bands: Vec<EqBand>,
}

impl Default for EqProfile {
    fn default() -> Self {
        flat_preset()
    }
}

impl EqProfile {
    /// Computes the preamp actually applied after optional safety headroom attenuation.
    pub fn effective_preamp_db(&self, sample_rate: f32) -> f32 {
        if self.bypass {
            return 0.0;
        }
        let base = self.preamp_db.clamp(-24.0, 12.0);
        if !self.auto_preamp {
            return base;
        }
        let filters = build_biquads(&self.bands, sample_rate);
        if filters.is_empty() {
            return base.min(0.0);
        }

        // Scan log-spaced points across the audible band so stacked boosts never clip.
        let mut max_curve_db = base;
        for step in 0..64 {
            let t = step as f32 / 63.0;
            let freq = 20.0 * (1_000.0_f32).powf(t);
            let bands_db: f32 = filters
                .iter()
                .map(|biquad| biquad.magnitude_db(freq, sample_rate))
                .sum();
            max_curve_db = max_curve_db.max(base + bands_db);
        }
        if max_curve_db > 0.0 {
            base - max_curve_db
        } else {
            base
        }
    }

    /// Evaluates the overall EQ frequency response (including effective preamp) in dB.
    pub fn response_db(&self, freq_hz: f32, sample_rate: f32) -> f32 {
        if self.bypass {
            return 0.0;
        }
        let preamp = self.effective_preamp_db(sample_rate);
        let filters = build_biquads(&self.bands, sample_rate);
        let bands_db: f32 = filters
            .iter()
            .map(|biquad| biquad.magnitude_db(freq_hz, sample_rate))
            .sum();
        preamp + bands_db
    }
}

fn band_biquad(band: &EqBand, sample_rate: f32) -> Biquad {
    let gain = band.gain_db.clamp(-18.0, 18.0);
    let q = band.q.clamp(0.1, 20.0);
    match band.filter_type {
        EqFilterType::Peaking => Biquad::peaking(band.freq_hz, gain, q, sample_rate),
        EqFilterType::LowShelf => Biquad::low_shelf(band.freq_hz, gain, q, sample_rate),
        EqFilterType::HighShelf => Biquad::high_shelf(band.freq_hz, gain, q, sample_rate),
    }
}

fn build_biquads(bands: &[EqBand], sample_rate: f32) -> Vec<Biquad> {
    bands
        .iter()
        .filter(|band| band.enabled && band.gain_db.abs() > 1e-4)
        .map(|band| band_biquad(band, sample_rate))
        .collect()
}

/// Real-time stereo EQ chain. Fixed capacity and `Copy` so audio threads never allocate or drop.
#[derive(Debug, Clone, Copy)]
pub struct EqChain {
    sample_rate: f32,
    bypass: bool,
    preamp_linear: f32,
    band_count: usize,
    left: [Biquad; MAX_EQ_BANDS],
    right: [Biquad; MAX_EQ_BANDS],
}

impl EqChain {
    pub fn new(profile: &EqProfile, sample_rate: u32) -> Self {
        let mut chain = Self {
            sample_rate: sample_rate.max(8_000) as f32,
            bypass: false,
            preamp_linear: 1.0,
            band_count: 0,
            left: [Biquad::identity(); MAX_EQ_BANDS],
            right: [Biquad::identity(); MAX_EQ_BANDS],
        };
        chain.update(profile);
        chain
    }

    pub fn update(&mut self, profile: &EqProfile) {
        let filters = build_biquads(&profile.bands, self.sample_rate);
        let preamp_db = profile.effective_preamp_db(self.sample_rate);
        self.bypass = profile.bypass;
        self.preamp_linear = 10.0_f32.powf(preamp_db / 20.0);
        self.band_count = filters.len().min(MAX_EQ_BANDS);
        for (index, biquad) in filters.into_iter().take(MAX_EQ_BANDS).enumerate() {
            self.left[index] = biquad;
            self.right[index] = biquad;
        }
    }

    pub fn process_frame(&mut self, left: f32, right: f32) -> (f32, f32) {
        if self.bypass {
            return (soft_limit(left), soft_limit(right));
        }

        let mut l = left * self.preamp_linear;
        let mut r = right * self.preamp_linear;
        for index in 0..self.band_count {
            l = self.left[index].process(l);
            r = self.right[index].process(r);
        }
        (soft_limit(l), soft_limit(r))
    }

    pub fn process_interleaved(&mut self, samples: &mut [f32]) {
        for frame in samples.as_chunks_mut::<CHANNELS>().0 {
            let (l, r) = self.process_frame(frame[0], frame[1]);
            frame[0] = l;
            frame[1] = r;
        }
    }
}

fn graphic_bands(gains: [f32; 10]) -> Vec<EqBand> {
    GRAPHIC_BAND_FREQS
        .iter()
        .zip(gains)
        .map(|(&freq_hz, gain_db)| EqBand {
            filter_type: EqFilterType::Peaking,
            freq_hz,
            gain_db,
            q: 1.41,
            enabled: true,
        })
        .collect()
}

pub fn flat_preset() -> EqProfile {
    EqProfile {
        name: "Flat".to_string(),
        preamp_db: 0.0,
        auto_preamp: true,
        bypass: false,
        bands: graphic_bands([0.0; 10]),
    }
}

pub fn built_in_presets() -> Vec<EqProfile> {
    vec![
        flat_preset(),
        EqProfile {
            name: "Bass Warmth".to_string(),
            preamp_db: 0.0,
            auto_preamp: true,
            bypass: false,
            bands: graphic_bands([4.0, 3.5, 2.0, 0.5, 0.0, 0.0, 0.0, 0.5, 1.0, 0.0]),
        },
        EqProfile {
            name: "Vocal Presence".to_string(),
            preamp_db: 0.0,
            auto_preamp: true,
            bypass: false,
            bands: graphic_bands([-2.0, -1.0, 0.0, 0.0, 1.0, 2.0, 3.5, 3.0, 1.5, 0.0]),
        },
        EqProfile {
            name: "Late Night".to_string(),
            preamp_db: 0.0,
            auto_preamp: true,
            bypass: false,
            bands: graphic_bands([-5.0, -4.0, -2.0, 0.5, 1.5, 2.0, 1.5, 0.5, -1.5, -3.0]),
        },
    ]
}

/// Parses an EqualizerAPO / AutoEq `ParametricEQ.txt` preset into an [`EqProfile`].
pub fn parse_parametric_eq(text: &str, name: &str) -> Result<EqProfile, String> {
    let mut preamp_db = 0.0_f32;
    let mut bands = Vec::new();
    let mut saw_preamp = false;

    for (line_num, raw_line) in text.lines().enumerate() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }

        if let Some(rest) = strip_prefix_ascii_ci(line, "Preamp:") {
            let db_str = rest
                .split_whitespace()
                .next()
                .ok_or_else(|| format!("line {}: missing preamp dB value", line_num + 1))?;
            preamp_db = db_str
                .parse::<f32>()
                .map_err(|_| format!("line {}: invalid preamp {db_str:?}", line_num + 1))?;
            saw_preamp = true;
            continue;
        }

        if line.len() >= 6 && line[..6].eq_ignore_ascii_case("Filter") {
            let Some((_, body)) = line.split_once(':') else {
                continue;
            };
            if let Some(band) = parse_filter_line(body.trim(), line_num + 1)? {
                bands.push(band);
            }
        }
    }

    if bands.is_empty() && !saw_preamp {
        return Err("file contained no Preamp or supported Filter lines".to_string());
    }

    Ok(EqProfile {
        name: name.to_string(),
        preamp_db,
        auto_preamp: !saw_preamp,
        bypass: false,
        bands,
    })
}

fn strip_prefix_ascii_ci<'a>(input: &'a str, prefix: &str) -> Option<&'a str> {
    if input.len() >= prefix.len() && input[..prefix.len()].eq_ignore_ascii_case(prefix) {
        Some(&input[prefix.len()..])
    } else {
        None
    }
}

fn parse_filter_line(body: &str, line_num: usize) -> Result<Option<EqBand>, String> {
    let tokens: Vec<&str> = body.split_whitespace().collect();
    if tokens.len() < 2 {
        return Ok(None);
    }

    let mut idx = 0;
    let enabled = if tokens[idx].eq_ignore_ascii_case("ON") {
        idx += 1;
        true
    } else if tokens[idx].eq_ignore_ascii_case("OFF") {
        idx += 1;
        false
    } else {
        true
    };

    if idx >= tokens.len() {
        return Ok(None);
    }

    let filter_type = match tokens[idx].to_ascii_uppercase().as_str() {
        "PK" | "PEQ" => EqFilterType::Peaking,
        "LS" | "LSC" | "LSQ" => EqFilterType::LowShelf,
        "HS" | "HSC" | "HSQ" => EqFilterType::HighShelf,
        _ => return Ok(None),
    };
    idx += 1;

    let mut freq_hz = None;
    let mut gain_db = 0.0_f32;
    let mut q = FRAC_1_SQRT_2;

    while idx + 1 < tokens.len() {
        match tokens[idx].to_ascii_uppercase().as_str() {
            "FC" => {
                freq_hz = Some(parse_f32(tokens[idx + 1], line_num, "frequency")?);
                idx += 2;
            }
            "GAIN" => {
                gain_db = parse_f32(tokens[idx + 1], line_num, "gain")?;
                idx += 2;
            }
            "Q" => {
                q = parse_f32(tokens[idx + 1], line_num, "Q")?;
                idx += 2;
            }
            _ => idx += 1,
        }
    }

    let freq_hz = freq_hz.ok_or_else(|| format!("line {line_num}: missing Fc frequency"))?;
    Ok(Some(EqBand {
        filter_type,
        freq_hz,
        gain_db,
        q,
        enabled,
    }))
}

fn parse_f32(token: &str, line_num: usize, label: &str) -> Result<f32, String> {
    token
        .parse::<f32>()
        .map_err(|_| format!("line {line_num}: invalid {label} {token:?}"))
}

/// Evaluates `EqProfile` over 64 log-spaced points from 20 Hz to 20 kHz for UI preview.
pub fn curve_points(profile: &EqProfile, sample_rate: u32) -> Vec<(f32, f32)> {
    let rate = sample_rate.max(8_000) as f32;
    (0..64)
        .map(|step| {
            let t = step as f32 / 63.0;
            let freq = 20.0 * (1_000.0_f32).powf(t);
            (freq, profile.response_db(freq, rate))
        })
        .collect()
}

pub fn default_sample_rate() -> u32 {
    SAMPLE_RATE
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rms(samples: &[f32]) -> f32 {
        (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32).sqrt()
    }

    #[test]
    fn peaking_filter_applies_expected_gain_at_center_frequency() {
        let profile = EqProfile {
            name: "Test".to_string(),
            preamp_db: 0.0,
            auto_preamp: false,
            bypass: false,
            bands: vec![EqBand {
                filter_type: EqFilterType::Peaking,
                freq_hz: 1_000.0,
                gain_db: 6.0,
                q: 1.41,
                enabled: true,
            }],
        };

        let mut chain = EqChain::new(&profile, SAMPLE_RATE);
        let input: Vec<f32> = (0..4_800)
            .flat_map(|i| {
                let s = 0.2 * (2.0 * PI * 1_000.0 * i as f32 / SAMPLE_RATE as f32).sin();
                [s, s]
            })
            .collect();
        let mut output = input.clone();
        chain.process_interleaved(&mut output);

        // Skip initial transient and check steady-state +6 dB (~2.0x amplitude).
        let gain_db = 20.0 * (rms(&output[960..]) / rms(&input[960..])).log10();
        assert!((gain_db - 6.0).abs() < 0.2, "got {gain_db} dB");
    }

    #[test]
    fn bypass_passes_signal_without_eq_coloration() {
        let mut profile = built_in_presets().remove(1);
        profile.bypass = true;

        let mut chain = EqChain::new(&profile, SAMPLE_RATE);
        let input: Vec<f32> = (0..480)
            .flat_map(|i| {
                let s = 0.3 * (2.0 * PI * 100.0 * i as f32 / SAMPLE_RATE as f32).sin();
                [s, s]
            })
            .collect();
        let mut output = input.clone();
        chain.process_interleaved(&mut output);

        for (got, expected) in output.iter().zip(&input) {
            assert!((got - expected).abs() < 1e-6);
        }
    }

    #[test]
    fn auto_preamp_attenuates_boosted_bands_below_zero_db() {
        let profile = EqProfile {
            name: "Boost".to_string(),
            preamp_db: 0.0,
            auto_preamp: true,
            bypass: false,
            bands: vec![EqBand {
                filter_type: EqFilterType::Peaking,
                freq_hz: 250.0,
                gain_db: 9.0,
                q: 1.0,
                enabled: true,
            }],
        };
        let preamp = profile.effective_preamp_db(SAMPLE_RATE as f32);
        assert!(
            preamp <= -8.5,
            "expected ~-9 dB safety preamp, got {preamp}"
        );
        assert!(profile.response_db(250.0, SAMPLE_RATE as f32) <= 0.25);
    }

    #[test]
    fn parses_equalizer_apo_parametric_eq_file() {
        let fixture = "\
# AutoEq fixture
Preamp: -6.2 dB
Filter 1: ON LSC Fc 105 Hz Gain 4.5 dB Q 0.70
Filter 2: ON PK Fc 2400 Hz Gain -3.1 dB Q 2.10
Filter 3: OFF HSC Fc 10000 Hz Gain 2.0 dB Q 0.71
Filter 4: ON PEQ Fc 6000 Hz Gain 1.5 dB Q 1.2
";
        let profile = parse_parametric_eq(fixture, "HD 650").unwrap();
        assert_eq!(profile.name, "HD 650");
        assert!((profile.preamp_db - (-6.2)).abs() < 1e-5);
        assert!(!profile.auto_preamp);
        assert_eq!(profile.bands.len(), 4);
        assert_eq!(profile.bands[0].filter_type, EqFilterType::LowShelf);
        assert_eq!(profile.bands[1].filter_type, EqFilterType::Peaking);
        assert!(!profile.bands[2].enabled);
        assert_eq!(profile.bands[2].filter_type, EqFilterType::HighShelf);
        assert_eq!(profile.bands[3].freq_hz, 6_000.0);
    }
}
