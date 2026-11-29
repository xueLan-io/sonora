//! Transport format and sample packing, independent of the Windows driver.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PcmFormat {
    pub float: bool,
    pub container_bits: u16,
    pub valid_bits: u16,
    pub extensible: bool,
}
impl PcmFormat {
    pub const fn pcm(container_bits: u16, valid_bits: u16, extensible: bool) -> Self {
        Self {
            float: false,
            container_bits,
            valid_bits,
            extensible,
        }
    }
    pub fn block_align(self) -> usize {
        self.container_bits as usize / 8 * 2
    }
    pub fn description(self) -> serde_json::Value {
        serde_json::json!({"encoding":if self.float {"float"} else {"pcm"},"container_bits":self.container_bits,
            "valid_bits":self.valid_bits,"descriptor":if self.extensible {"WAVEFORMATEXTENSIBLE"} else {"WAVEFORMATEX"},
            "block_align":self.block_align(),"channel_mask":if self.extensible {Some(3)} else {None}})
    }
}
pub fn pack(samples: &[f32], output: &mut [u8], format: PcmFormat) {
    let bytes = (format.container_bits / 8) as usize;
    debug_assert_eq!(output.len(), samples.len() * bytes);
    for (sample, target) in samples.iter().zip(output.chunks_exact_mut(bytes)) {
        let value = if sample.is_finite() {
            sample.clamp(-1.0, 1.0) as f64
        } else {
            0.0
        };
        if format.float {
            target.copy_from_slice(&(value as f32).to_le_bytes());
        } else {
            let limit = (1i64 << (format.valid_bits - 1)) as f64;
            let integer = (value * limit).round().clamp(-limit, limit - 1.0) as i64;
            // WAVEFORMATEXTENSIBLE valid bits are left-aligned in the container.
            let aligned = (integer << (format.container_bits - format.valid_bits)) as i32;
            target.copy_from_slice(&aligned.to_le_bytes()[..bytes]);
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn independent_decode_preserves_stereo_and_valid_bit_alignment() {
        for f in [
            PcmFormat::pcm(16, 16, false),
            PcmFormat::pcm(24, 24, false),
            PcmFormat::pcm(32, 24, true),
            PcmFormat::pcm(32, 32, true),
        ] {
            let input = [-1.0, 1.0, -0.25, 0.5, f32::NAN, f32::INFINITY];
            let bytes = f.container_bits as usize / 8;
            let mut packed = vec![0; input.len() * bytes];
            pack(&input, &mut packed, f);
            for (i, chunk) in packed.chunks_exact(bytes).enumerate() {
                let mut word = if chunk[bytes - 1] & 128 != 0 {
                    [255; 4]
                } else {
                    [0; 4]
                };
                word[..bytes].copy_from_slice(chunk);
                let value =
                    i32::from_le_bytes(word) as f64 / (1u64 << (f.container_bits - 1)) as f64;
                let expected = if input[i].is_finite() {
                    input[i] as f64
                } else {
                    0.0
                };
                assert!((value - expected).abs() <= 1.0 / (1u64 << (f.valid_bits - 1)) as f64);
                if f.valid_bits < f.container_bits {
                    assert_eq!(chunk[0], 0);
                }
            }
        }
    }
    #[test]
    fn float_sanitizes_nonfinite_and_clamps() {
        let mut packed = [0; 16];
        pack(
            &[-2., 2., f32::NAN, f32::NEG_INFINITY],
            &mut packed,
            PcmFormat {
                float: true,
                container_bits: 32,
                valid_bits: 32,
                extensible: false,
            },
        );
        let decoded: Vec<_> = packed
            .chunks_exact(4)
            .map(|c| f32::from_le_bytes(c.try_into().unwrap()))
            .collect();
        assert_eq!(decoded, [-1., 1., 0., 0.]);
    }
}
