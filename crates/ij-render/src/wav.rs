//! Tiny WAV reader (PCM16/24/32, float32/64, WAVE_FORMAT_EXTENSIBLE) and float32 stereo writer,
//! a line-by-line port of IronjawClassics tools/wavio.h.

pub struct Wav {
    pub sr: u32,
    pub l: Vec<f32>,
    pub r: Vec<f32>,
}

pub fn read(path: &str) -> Option<Wav> {
    let b = std::fs::read(path).ok()?;
    let u16_ = |o: usize| b[o] as u32 | (b[o + 1] as u32) << 8;
    let u32_ = |o: usize| u16_(o) | (u16_(o + 2) << 16);
    let (mut tag, mut ch, mut bits, mut sr) = (0u32, 0usize, 0u32, 44100u32);
    let mut data: Option<(usize, usize)> = None;
    let mut pos = 12usize;
    while pos + 8 <= b.len() {
        let sz = u32_(pos + 4) as usize;
        if &b[pos..pos + 4] == b"fmt " {
            tag = u16_(pos + 8);
            ch = u16_(pos + 10) as usize;
            sr = u32_(pos + 12);
            bits = u16_(pos + 22);
            if tag == 0xfffe {
                tag = u16_(pos + 32);
            }
        }
        if &b[pos..pos + 4] == b"data" {
            data = Some((pos + 8, sz.min(b.len() - pos - 8)));
            break;
        }
        pos += 8 + sz + (sz & 1);
    }
    let (d0, dlen) = data?;
    if ch == 0 {
        return None;
    }
    let bps = (bits / 8) as usize;
    let n = dlen / (bps * ch);
    let mut w = Wav { sr, l: vec![0.0; n], r: vec![0.0; n] };
    for i in 0..n {
        for c in 0..ch.min(2) {
            let p = &b[d0 + (i * ch + c) * bps..];
            let v: f64 = if tag == 3 {
                if bits == 32 { f32::from_le_bytes([p[0], p[1], p[2], p[3]]) as f64 } else { f64::from_le_bytes(p[..8].try_into().unwrap()) }
            } else if bits == 16 {
                i16::from_le_bytes([p[0], p[1]]) as f64 / 32768.0
            } else if bits == 24 {
                let x = ((p[0] as i32) << 8) | ((p[1] as i32) << 16) | ((p[2] as i32) << 24);
                (x >> 8) as f64 / 8388608.0
            } else {
                i32::from_le_bytes([p[0], p[1], p[2], p[3]]) as f64 / 2147483648.0
            };
            if c == 0 { w.l[i] = v as f32 } else { w.r[i] = v as f32 }
        }
    }
    if ch == 1 {
        w.r = w.l.clone();
    }
    Some(w)
}

pub fn write(path: &str, w: &Wav) -> bool {
    let n = w.l.len() as u32;
    let dbytes = n * 8;
    let mut o = Vec::with_capacity(44 + dbytes as usize);
    o.extend_from_slice(b"RIFF");
    o.extend_from_slice(&(36 + dbytes).to_le_bytes());
    o.extend_from_slice(b"WAVEfmt ");
    o.extend_from_slice(&16u32.to_le_bytes());
    o.extend_from_slice(&3u16.to_le_bytes());
    o.extend_from_slice(&2u16.to_le_bytes());
    o.extend_from_slice(&w.sr.to_le_bytes());
    o.extend_from_slice(&(w.sr * 8).to_le_bytes());
    o.extend_from_slice(&8u16.to_le_bytes());
    o.extend_from_slice(&32u16.to_le_bytes());
    o.extend_from_slice(b"data");
    o.extend_from_slice(&dbytes.to_le_bytes());
    for i in 0..n as usize {
        o.extend_from_slice(&w.l[i].to_le_bytes());
        o.extend_from_slice(&w.r[i].to_le_bytes());
    }
    std::fs::write(path, o).is_ok()
}
