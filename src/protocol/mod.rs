//! Battery HID protocol decoders and shared decoded reading type.

pub mod mchose;
pub mod rapoo;

pub type Decoded = (Option<u8>, crate::model::BatteryState);
