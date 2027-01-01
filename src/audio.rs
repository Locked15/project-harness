//! One press owns one input stream. Releasing or cancelling drops the device.
//! The caller also expires a held press after 30 seconds of wall time.

#[cfg(not(feature = "microphone"))]
pub struct Capture(());

#[cfg(not(feature = "microphone"))]
impl Capture {
    pub fn start() -> Result<Self, &'static str> {
        Err("microphone support disabled")
    }

    pub fn finish(self) -> Result<Vec<i16>, &'static str> {
        Err("microphone support disabled")
    }
}

#[cfg(feature = "microphone")]
pub use device::Capture;

#[cfg(feature = "microphone")]
mod device {
    use super::pcm::Buffer;
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
    use cpal::{Sample, SampleFormat, StreamConfig};
    use std::sync::{Arc, Mutex};

    pub struct Capture {
        stream: cpal::Stream,
        buffer: Arc<Mutex<Buffer>>,
    }

    impl Capture {
        pub fn start() -> Result<Self, &'static str> {
            let input = cpal::default_host()
                .default_input_device()
                .ok_or("no input device")?;
            let default = input
                .default_input_config()
                .map_err(|_| "no input format")?;
            let config = default.config();
            let buffer = Arc::new(Mutex::new(Buffer::new(
                config.sample_rate.0 as usize,
                usize::from(config.channels),
            )?));
            let stream = match default.sample_format() {
                SampleFormat::I8 => build::<i8>,
                SampleFormat::I16 => build::<i16>,
                SampleFormat::I32 => build::<i32>,
                SampleFormat::I64 => build::<i64>,
                SampleFormat::U8 => build::<u8>,
                SampleFormat::U16 => build::<u16>,
                SampleFormat::U32 => build::<u32>,
                SampleFormat::U64 => build::<u64>,
                SampleFormat::F32 => build::<f32>,
                SampleFormat::F64 => build::<f64>,
                _ => return Err("unsupported input format"),
            }(&input, &config, buffer.clone())?;
            stream.play().map_err(|_| "cannot start microphone")?;
            Ok(Self { stream, buffer })
        }

        pub fn finish(self) -> Result<Vec<i16>, &'static str> {
            drop(self.stream);
            self.buffer.lock().map_err(|_| "input failed")?.finish()
        }
    }

    fn build<T: cpal::SizedSample>(
        input: &cpal::Device,
        config: &StreamConfig,
        buffer: Arc<Mutex<Buffer>>,
    ) -> Result<cpal::Stream, &'static str>
    where
        f32: cpal::FromSample<T>,
    {
        let errors = buffer.clone();
        input
            .build_input_stream(
                config,
                move |samples: &[T], _| {
                    if let Ok(mut b) = buffer.lock() {
                        b.push(samples, f32::from_sample);
                    }
                },
                move |_| {
                    if let Ok(mut b) = errors.lock() {
                        b.error = Some("input stream failed");
                    }
                },
                None,
            )
            .map_err(|_| "cannot open microphone")
    }
}

#[cfg(any(feature = "microphone", test))]
mod pcm {
    use std::f32::consts::PI;
    use zeroize::Zeroizing;

    const RATE: usize = 16_000;

    pub(super) struct Buffer {
        channels: usize,
        rate: usize,
        mono: Zeroizing<Vec<f32>>,
        pub(super) error: Option<&'static str>,
    }

    impl Buffer {
        pub(super) fn new(rate: usize, channels: usize) -> Result<Self, &'static str> {
            if !(8000..=192_000).contains(&rate) || !(1..=32).contains(&channels) {
                return Err("unsupported input configuration");
            }
            Ok(Self {
                channels,
                rate,
                mono: Zeroizing::new(Vec::with_capacity(rate * 30)),
                error: None,
            })
        }

        // Mix in the callback without allocating or resampling on the audio thread.
        pub(super) fn push<T: Copy>(&mut self, data: &[T], convert: impl Fn(T) -> f32) {
            if self.error.is_some() {
                return;
            }
            let frames = data.chunks_exact(self.channels);
            if !frames.remainder().is_empty() {
                self.error = Some("incomplete input frame");
                return;
            }
            if frames.len() > self.rate * 30 - self.mono.len() {
                self.error = Some("recording exceeds 30 seconds");
                return;
            }
            for frame in frames {
                let value = frame.iter().copied().map(&convert).sum::<f32>() / self.channels as f32;
                if !value.is_finite() {
                    self.error = Some("invalid input sample");
                    return;
                }
                self.mono.push(value.clamp(-1.0, 1.0));
            }
        }

        pub(super) fn finish(&self) -> Result<Vec<i16>, &'static str> {
            if let Some(error) = self.error {
                return Err(error);
            }
            let audio = resample(&self.mono, self.rate);
            // Reject DC and quiet input below roughly -60 dBFS in every 20 ms window.
            if !audio.as_chunks::<{ RATE / 50 }>().0.iter().any(|chunk| {
                let mean = chunk.iter().map(|&x| x as f32).sum::<f32>() / chunk.len() as f32;
                chunk
                    .iter()
                    .map(|&x| (x as f32 - mean).powi(2))
                    .sum::<f32>()
                    > 32.0 * 32.0 * chunk.len() as f32
            }) {
                return Err("silent or short input");
            }
            Ok(audio)
        }
    }

    fn pcm16(x: f32) -> i16 {
        (x * 32768.0).round() as i16
    }

    // Blackman-windowed sinc low-pass. Expand the kernel when decimating so
    // frequencies above the output Nyquist limit do not fold into speech.
    fn kernel(radius: usize, phase: f32, scale: f32) -> Vec<f32> {
        let mut taps: Vec<_> = (0..=2 * radius)
            .map(|i| {
                let distance = i as f32 - radius as f32 - phase;
                let x = PI * distance * 0.85 / scale;
                let w = PI * (distance / radius as f32).clamp(-1., 1.);
                let sinc = if x == 0.0 { 1.0 } else { x.sin() / x };
                sinc * (0.42 + 0.5 * w.cos() + 0.08 * (2.0 * w).cos())
            })
            .collect();
        let sum: f32 = taps.iter().sum();
        taps.iter_mut().for_each(|tap| *tap /= sum);
        taps
    }

    pub(super) fn resample(input: &[f32], rate: usize) -> Vec<i16> {
        if rate == RATE {
            return input.iter().copied().map(pcm16).collect();
        }
        let count = (input.len() as u64 * RATE as u64 / rate as u64) as usize;
        let mut output = Vec::with_capacity(count);
        let scale = (rate as f32 / RATE as f32).max(1.0);
        let radius = (12.0 * scale).ceil() as usize;
        // Exact phases for common device rates divisible by 50 Hz.
        const PHASES: usize = RATE / 50;
        let mut bank = vec![None; PHASES];
        let (mut center, mut remainder) = (0, 0);
        for _ in 0..count {
            let phase = remainder / 50;
            let taps = bank[phase]
                .get_or_insert_with(|| kernel(radius, phase as f32 / PHASES as f32, scale));
            let y = if center >= radius && center + radius < input.len() {
                input[center - radius..=center + radius]
                    .iter()
                    .zip(taps.iter())
                    .map(|(x, w)| x * w)
                    .sum()
            } else {
                // Extend endpoints instead of injecting silence at both edges.
                taps.iter()
                    .enumerate()
                    .map(|(i, w)| {
                        input[(center + i).saturating_sub(radius).min(input.len() - 1)] * w
                    })
                    .sum()
            };
            output.push(pcm16(y));
            remainder += rate;
            center += remainder / RATE;
            remainder %= RATE;
        }
        output
    }
}

#[cfg(test)]
mod tests {
    use super::pcm::Buffer;
    use std::f32::consts::TAU;

    #[test]
    #[cfg(not(feature = "microphone"))]
    fn disabled() {
        assert!(super::Capture::start().is_err());
    }

    fn tone(rate: usize, hz: f32, index: usize) -> f32 {
        (TAU * hz * index as f32 / rate as f32).sin()
    }

    #[test]
    fn host_rates_stereo_to_pcm16() {
        for rate in [8000, 16000, 44100, 48000, 96000] {
            let mut input = Buffer::new(rate, 2).unwrap();
            let stereo: Vec<_> = (0..rate / 10)
                .flat_map(|i| [tone(rate, 440., i), 0.])
                .collect();
            for batch in stereo.chunks(256) {
                input.push(batch, |x| x);
            }
            let pcm = input.finish().unwrap();
            assert_eq!(pcm.len(), 1600);
            for (i, &sample) in pcm.iter().enumerate().take(1580).skip(20) {
                let expected = 16384. * tone(16000, 440., i);
                assert!(
                    (sample as f32 - expected).abs() < 30.,
                    "rate {rate}, sample {i}"
                );
            }
        }
    }

    #[test]
    fn rejects_aliasing() {
        let data: Vec<_> = (0..4800).map(|i| tone(48000, 11000., i)).collect();
        // Ignore edge transients from the abrupt start and stop of the tone.
        let pcm = super::pcm::resample(&data, 48000);
        assert!(pcm[20..1580].iter().all(|&x| x.unsigned_abs() < 40));
    }

    #[test]
    fn silence_dc_and_errors_do_not_reach_stt() {
        assert!(Buffer::new(0, 1).is_err());
        assert!(Buffer::new(48000, 0).is_err());
        for v in [0., 0.2, f32::NAN] {
            let mut input = Buffer::new(44100, 1).unwrap();
            assert!(input.finish().is_err());
            input.push(&[v; 4410], |x| x);
            assert!(input.finish().is_err());
        }
        let mut input = Buffer::new(16000, 2).unwrap();
        input.push(&[0.1], |x| x);
        assert!(input.error.is_some());
    }

    #[test]
    fn bounded_and_saturating() {
        let mut input = Buffer::new(16000, 1).unwrap();
        let data = [1.01, -1.02].repeat(240000);
        input.push(&data, |x| x);
        let pcm = input.finish().unwrap();
        assert_eq!(pcm.len(), 480000);
        assert_eq!(pcm[..2], [i16::MAX, i16::MIN]);
        input.push(&[0.], |x| x);
        assert!(input.finish().is_err());
    }
}
