//! Deterministic, dependency-free FLAC verbatim frames with known PCM samples.
//! The fixture encoder is test-only and is not shipped in the application.
use std::path::Path;

pub fn signal(rate: u32, seconds: f64, kind: &str) -> Vec<Vec<i32>> {
    (0..(rate as f64 * seconds) as usize)
        .map(|i| {
            let sine = |hz: f64| {
                ((i as f64 / rate as f64 * hz * std::f64::consts::TAU).sin() * 12000.0).round()
                    as i32
            };
            let l = sine(440.0);
            match kind {
                "left" => vec![l, 0],
                "right" => vec![0, sine(997.0)],
                "opposite" => vec![l, -l],
                "mono" => vec![l],
                _ => vec![l, sine(997.0)],
            }
        })
        .collect()
}

fn crc8(bytes: &[u8]) -> u8 {
    bytes.iter().fold(0, |mut crc, &b| {
        crc ^= b;
        for _ in 0..8 {
            crc = if crc & 0x80 != 0 {
                (crc << 1) ^ 7
            } else {
                crc << 1
            };
        }
        crc
    })
}
fn crc16(bytes: &[u8]) -> u16 {
    bytes.iter().fold(0, |mut crc, &b| {
        crc ^= (b as u16) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x8005
            } else {
                crc << 1
            };
        }
        crc
    })
}
struct Bits {
    bytes: Vec<u8>,
    count: usize,
}
impl Bits {
    fn push(&mut self, value: i32, width: usize) {
        for bit in (0..width).rev() {
            if self.count % 8 == 0 {
                self.bytes.push(0);
            }
            let last = self.bytes.len() - 1;
            self.bytes[last] |= (((value as u32 >> bit) & 1) as u8) << (7 - self.count % 8);
            self.count += 1;
        }
    }
}

pub fn write(path: &Path, rate: u32, pcm: &[Vec<i32>], assignment: Option<u8>) {
    let ch = pcm[0].len();
    let assignment = assignment.unwrap_or((ch - 1) as u8);
    let mut stream = b"fLaC\x80\0\0\x22".to_vec();
    // A fixed-block stream excludes the final short frame from the minimum.
    let min = 4096u16;
    stream.extend_from_slice(&min.to_be_bytes());
    stream.extend_from_slice(&4096u16.to_be_bytes());
    stream.extend_from_slice(&[0; 6]); // variable frame byte size
    let info = ((rate as u64) << 44) | (((ch - 1) as u64) << 41) | (15u64 << 36) | pcm.len() as u64;
    stream.extend_from_slice(&info.to_be_bytes());
    stream.extend_from_slice(&[0; 16]); // unknown MD5 allowed
    for (index, block) in pcm.chunks(4096).enumerate() {
        assert!(index < 128, "fixture uses one-byte frame number");
        let rate_code = match rate {
            44100 => 9,
            48000 => 10,
            96000 => 11,
            _ => panic!("fixture sample rate"),
        };
        let mut header = vec![
            0xff,
            0xf8,
            0x70 | rate_code,
            (assignment << 4) | 8,
            index as u8,
        ];
        header.extend_from_slice(&((block.len() - 1) as u16).to_be_bytes());
        header.push(crc8(&header));
        let mut bits = Bits {
            bytes: header,
            count: 64,
        };
        for channel in 0..ch {
            bits.push(2, 8); // verbatim subframe
            let side = (assignment == 8 && channel == 1)
                || (assignment == 9 && channel == 0)
                || (assignment == 10 && channel == 1);
            for frame in block {
                let value = match assignment {
                    8 => {
                        if channel == 0 {
                            frame[0]
                        } else {
                            frame[0] - frame[1]
                        }
                    }
                    9 => {
                        if channel == 0 {
                            frame[0] - frame[1]
                        } else {
                            frame[1]
                        }
                    }
                    10 => {
                        if channel == 0 {
                            (frame[0] + frame[1]) >> 1
                        } else {
                            frame[0] - frame[1]
                        }
                    }
                    _ => frame[channel],
                };
                bits.push(value, if side { 17 } else { 16 });
            }
        }
        let crc = crc16(&bits.bytes);
        bits.bytes.extend_from_slice(&crc.to_be_bytes());
        stream.extend_from_slice(&bits.bytes);
    }
    std::fs::write(path, stream).unwrap();
}
