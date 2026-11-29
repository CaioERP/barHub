//! MCHOSE V9 PRO battery HID protocol decoder.
// Protocol per BatteryHub docs/driver description (BLK, report 0x55 cmd 0x65); reimplemented, not copied.

use crate::model::BatteryState;
use crate::protocol::Decoded;

pub const VID: u16 = 0x291D;
pub const PID: u16 = 0x385D;
pub const USAGE_PAGE: u16 = 0xFF90;
pub const USAGE: u16 = 0x0001;

const REPORT_ID: u8 = 0x55;
const BATTERY_CMD: u8 = 0x65;
const QUERY_ARG: u8 = 0x01;

/// Build the 64-byte HID output report that queries the MCHOSE V9 PRO battery status.
pub fn query_frame() -> [u8; 64] {
    let mut frame = [0u8; 64];
    frame[0] = REPORT_ID;
    frame[1] = BATTERY_CMD;
    frame[2] = QUERY_ARG;
    frame
}

/// Decode an input HID report from the MCHOSE V9 PRO vendor collection.
pub fn decode(report: &[u8]) -> Option<Decoded> {
    if report.len() < 4 || report[0] != REPORT_ID || report[1] != BATTERY_CMD {
        return None;
    }

    let percent = report[2];
    let state = match report[3] {
        0x1A => return Some((None, BatteryState::Sleeping)),
        0x02 => BatteryState::Discharging,
        0x03 => BatteryState::Charging,
        0x04 => BatteryState::Full,
        _ => BatteryState::Unknown,
    };

    if percent > 100 {
        return None;
    }

    Some((Some(percent), state))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::BatteryState::*;

    #[test]
    fn query_is_55_65_01_padded() {
        let f = query_frame();
        assert_eq!(&f[..3], &[0x55, 0x65, 0x01]);
        assert!(f[3..].iter().all(|b| *b == 0));
    }

    #[test]
    fn discharging_40() {
        assert_eq!(decode(&[0x55, 0x65, 0x28, 0x02]), Some((Some(40), Discharging)));
    }

    #[test]
    fn charging() {
        assert_eq!(decode(&[0x55, 0x65, 0x32, 0x03]), Some((Some(50), Charging)));
    }

    #[test]
    fn full() {
        assert_eq!(decode(&[0x55, 0x65, 0x64, 0x04]), Some((Some(100), Full)));
    }

    #[test]
    fn sleep_has_no_percent() {
        assert_eq!(decode(&[0x55, 0x65, 0x00, 0x1A]), Some((None, Sleeping)));
    }

    #[test]
    fn percent_over_100_rejected() {
        assert_eq!(decode(&[0x55, 0x65, 0x65, 0x02]), None);
    }

    #[test]
    fn unknown_state_keeps_percent() {
        assert_eq!(decode(&[0x55, 0x65, 0x28, 0x07]), Some((Some(40), Unknown)));
    }

    #[test]
    fn wrong_header_or_short_ignored() {
        assert_eq!(decode(&[0x55, 0x66, 0x28, 0x02]), None);
        assert_eq!(decode(&[0x55, 0x65, 0x28]), None);
    }

    #[test]
    fn trailing_padding_ok() {
        let mut v = vec![0x55, 0x65, 0x28, 0x02];
        v.resize(64, 0);
        assert_eq!(decode(&v), Some((Some(40), Discharging)));
    }

    #[test]
    fn real_frame_90_discharging() {
        // Captured 2026-11-28 from the owner's V9 PRO receiver (FF90:0001, 64-byte reply ~23 ms after the query).
        let mut f = [0u8; 64];
        f[..4].copy_from_slice(&[0x55, 0x65, 0x5A, 0x02]);
        assert_eq!(decode(&f), Some((Some(90), Discharging)));
    }
}
