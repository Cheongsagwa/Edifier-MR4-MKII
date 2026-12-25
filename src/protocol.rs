//! Edifier ConneX BLE 제어 프로토콜 (MR4 MKII 펌웨어 1.0.1 실물에서 확인).
//! 요청 `AA 0C cmd lenHi lenLo payload sum`, 응답 `BB EC cmd lenHi lenLo payload sum`.
//! 구조는 tomcoolpxl/edifier-mr-volume (MIT) 문서를 참고했다.
//! 펌웨어 쓰기는 일부러 넣지 않았다 — 실패하면 스피커가 고장 날 수 있다.

pub const GET_VOLUME: u8 = 0x66;
pub const SET_VOLUME: u8 = 0x67;
pub const GET_FIRMWARE: u8 = 0xC6;
pub const GET_SOUND: u8 = 0xD5;
pub const SET_SOUND: u8 = 0xC4;
pub const GET_EQ: u8 = 0x43;
pub const SET_EQ_BAND: u8 = 0x44;

/// EQ 값은 0..=12, 6 이 0 dB, 한 칸 0.5 dB
pub const MAX_GAIN: u8 = 12;
pub const MODES: u8 = 3;

/// (광고 UUID, 서비스 UUID). 둘째는 문서에만 있는 다른 하드웨어 판
pub const MODELS: [(u128, u128); 2] = [
    (0x00006a03_0000_1000_8000_00805f9b34fb, 0x48096a03_1a48_11e9_ab14_d663bd873d93),
    (0x00007d03_0000_1000_8000_00805f9b34fb, 0x48097d03_1a48_11e9_ab14_d663bd873d93),
];
pub const NOTIFY: u128 = 0x48090001_1a48_11e9_ab14_d663bd873d93;
pub const WRITE: u128 = 0x48090002_1a48_11e9_ab14_d663bd873d93;

#[derive(Debug, Clone, PartialEq)]
pub struct Frame {
    pub command: u8,
    pub payload: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Volume {
    pub level: u8,
    pub max: u8,
}

/// 사운드 모드와 공간 보정 6바이트. 모드를 바꿀 때 보정 값은 받은 그대로 돌려줘야 한다
#[derive(Debug, Clone, PartialEq)]
pub struct Sound {
    pub mode: u8,
    pub tuning: [u8; 6],
}

#[derive(Debug, Clone, PartialEq)]
pub struct Band {
    pub index: u8,
    pub hz: u16,
    pub gain: u8,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Eq {
    pub slot: u8,
    pub bands: Vec<Band>,
}

fn sum(bytes: &[u8]) -> u8 {
    bytes.iter().fold(0, |a, b| a.wrapping_add(*b))
}

pub fn packet(command: u8, payload: &[u8]) -> Vec<u8> {
    let len = payload.len() as u16;
    let mut p = vec![0xAA, 0x0C, command, (len >> 8) as u8, len as u8];
    p.extend_from_slice(payload);
    p.push(sum(&p));
    p
}

/// 알림 하나를 프레임으로 나눈다. 깨진 곳에서 멈춘다
pub fn parse(mut data: &[u8]) -> Vec<Frame> {
    let mut frames = Vec::new();
    while data.len() >= 6 && data[0] == 0xBB {
        let end = 5 + u16::from_be_bytes([data[3], data[4]]) as usize;
        if data.len() <= end || sum(&data[..end]) != data[end] {
            break;
        }
        frames.push(Frame { command: data[2], payload: data[5..end].to_vec() });
        data = &data[end + 1..];
    }
    frames
}

pub fn volume(f: &Frame) -> Option<Volume> {
    match (f.command, f.payload.as_slice()) {
        (GET_VOLUME, &[max, level]) if max > 0 && level <= max => Some(Volume { level, max }),
        _ => None,
    }
}

pub fn sound(f: &Frame) -> Option<Sound> {
    let (&mode, tuning) = f.payload.split_first()?;
    let tuning = tuning.try_into().ok()?;
    (f.command == GET_SOUND && mode < MODES).then_some(Sound { mode, tuning })
}

/// `[12][밴드 수][슬롯]` 다음 밴드마다 `[번호][주파수 2][값]`
pub fn eq(f: &Frame) -> Option<Eq> {
    let &[12, count, slot, ref rest @ ..] = f.payload.as_slice() else { return None };
    if f.command != GET_EQ || count == 0 {
        return None;
    }
    let bands: Vec<Band> = rest
        .chunks_exact(4)
        .take(count as usize)
        .map(|b| Band { index: b[0], hz: u16::from_be_bytes([b[1], b[2]]), gain: b[3] })
        .collect();
    (bands.len() == count as usize && bands.iter().all(|b| b.gain <= MAX_GAIN)).then_some(Eq { slot, bands })
}

pub fn firmware(f: &Frame) -> Option<String> {
    (f.command == GET_FIRMWARE && !f.payload.is_empty())
        .then(|| f.payload.iter().map(u8::to_string).collect::<Vec<_>>().join("."))
}

pub fn set_mode(current: &Sound, mode: u8) -> Vec<u8> {
    let mut payload = vec![mode.min(MODES - 1)];
    payload.extend_from_slice(&current.tuning);
    packet(SET_SOUND, &payload)
}

pub fn set_band(slot: u8, band: &Band, gain: u8) -> Vec<u8> {
    let [hi, lo] = band.hz.to_be_bytes();
    packet(SET_EQ_BAND, &[slot, band.index, hi, lo, gain.min(MAX_GAIN)])
}

#[cfg(test)]
mod tests {
    //! 응답은 모두 실제 MR4 MKII 에서 받은 것
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }
    fn one(s: &str) -> Frame {
        let mut f = parse(&hex(s));
        assert_eq!(f.len(), 1);
        f.remove(0)
    }

    #[test]
    fn query() {
        assert_eq!(packet(GET_VOLUME, &[]), hex("AA0C6600001C"));
        assert_eq!(packet(SET_VOLUME, &[4]), hex("AA0C6700010422"));
    }

    #[test]
    fn reads_volume_and_firmware() {
        assert_eq!(volume(&one("BBEC6600021E0532")), Some(Volume { level: 5, max: 30 }));
        assert_eq!(firmware(&one("BBECC6000301000172")).as_deref(), Some("1.0.1"));
    }

    #[test]
    fn mode_keeps_tuning() {
        let s = sound(&one("BBECD500070002001E030200A8")).unwrap();
        assert_eq!(s.mode, 0);
        assert_eq!(set_mode(&s, 1)[5..12], hex("0102001E030200"));
    }

    #[test]
    fn reads_and_writes_eq() {
        let e = eq(&one("BBEC43003C0C090100003E0601007D060200FA060301F4060403E8060507D006060FA006071F4006083E80061CF8876AEC82ACEC9AB4EB939CC2A0ED9AA8EAB3BC2B")).unwrap();
        assert_eq!(e.bands.iter().map(|b| b.hz).collect::<Vec<_>>(), [62, 125, 250, 500, 1000, 2000, 4000, 8000, 16000]);
        assert!(e.bands.iter().all(|b| b.gain == 6));
        assert_eq!(set_band(e.slot, &e.bands[0], 11), hex("AA0C4400050100003E0B49"));
        assert_eq!(set_band(e.slot, &e.bands[0], 99)[9], 12);
    }

    #[test]
    fn rejects_broken_frames() {
        for bad in ["BBEC6600021E0533", "BBEC6600021E", "BBEC66FFFF1E0532", ""] {
            assert!(parse(&hex(bad)).is_empty(), "{bad}");
        }
        assert_eq!(parse(&hex("BBEC6600021E0532BBECB100010059")).len(), 2);
        assert_eq!(eq(&Frame { command: GET_EQ, payload: vec![12, 9, 1, 0, 0, 62, 6] }), None);
    }
}
