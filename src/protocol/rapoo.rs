//! Rapoo battery HID protocol decoder.
// Protocol per BatteryHub docs/rapoo.md (report 0x07); reimplemented, not copied. Format unverified for PID 1413 until Task 4.

use crate::model::BatteryState;
use crate::protocol::Decoded;

pub const VID: u16 = 0x24AE;
pub const PID: u16 = 0x1413;
pub const USAGE_PAGE: u16 = 0xFF00;
pub const USAGE: u16 = 0x0002;

const REPORT_ID: u8 = 0x07;

/// Decode an input HID status report from the Rapoo vendor collection.
pub fn decode(report: &[u8]) -> Option<Decoded> {
    if report.len() < 9 || report[0] != REPORT_ID {
        return None;
    }

    let state = match report[7] {
        0x01 => BatteryState::Discharging,
        0x02 => BatteryState::Charging,
        _ => return None,
    };

    let percent = report[8];
    if percent > 100 {
        return None;
    }

    Some((Some(percent), state))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::BatteryState::*;

    fn hex(s: &str) -> Vec<u8> {
        s.split_whitespace()
            .map(|b| u8::from_str_radix(b, 16).unwrap())
            .collect()
    }

    #[test]
    fn receiver_25_discharging() {
        assert_eq!(
            decode(&hex("07 20 03 20 03 20 03 01 19 00 04 84 00 17 46 00 02 03 BC")),
            Some((Some(25), Discharging))
        );
    }

    #[test]
    fn receiver_100() {
        assert_eq!(
            decode(&hex("07 10 03 40 06 40 06 01 64 00 03 01 00 14 46 01")),
            Some((Some(100), Discharging))
        );
    }

    #[test]
    fn charging_state_2() {
        assert_eq!(
            decode(&hex("07 20 03 20 03 20 03 02 32 00 00 00 00 00 00 00")),
            Some((Some(50), Charging))
        );
    }

    #[test]
    fn invalid_state_0_ignored() {
        assert_eq!(
            decode(&hex("07 20 03 20 03 20 03 00 32 00 00 00 00 00 00 00")),
            None
        );
    }

    #[test]
    fn other_report_id_ignored() {
        assert_eq!(
            decode(&hex("08 20 03 20 03 20 03 01 32 00 00 00 00 00 00 00")),
            None
        );
    }

    #[test]
    fn short_ignored() {
        assert_eq!(decode(&hex("07 20 03 20 03 20 03 01")), None);
    }

    #[test]
    fn percent_over_100_ignored() {
        assert_eq!(
            decode(&hex("07 20 03 20 03 20 03 01 65 00 00 00 00 00 00 00")),
            None
        );
    }

    #[test]
    fn real_frame_vt7_100_discharging() {
        // Captured 2026-11-28 from the owner's VT7 receiver (FF00:0002, 19-byte input report, pushed every ~3 s).
        assert_eq!(
            decode(&hex("07 10 01 20 03 20 03 01 64 00 03 81 00 13 46 01 00 05 B4")),
            Some((Some(100), Discharging))
        );
    }
}
