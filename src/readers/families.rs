//! HID battery device family matching and enumeration.

use std::collections::BTreeMap;
use std::ffi::CString;

use hidapi::HidApi;

use crate::model::{self, DeviceId, DeviceInfo, DeviceKind};
use crate::protocol::{mchose, rapoo};

/// Supported HID battery protocol families recognized by VID and vendor collection usage.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Family {
    Rapoo,
    Mchose,
}

impl Family {
    /// Lowercase family tag used inside stable `hid:<family>:<VID>:<PID>` device IDs.
    pub fn id_prefix(self) -> &'static str {
        match self {
            Family::Rapoo => "rapoo",
            Family::Mchose => "mchose",
        }
    }

    /// Fallback display name when the HID product string is missing or empty.
    pub fn default_name(self) -> &'static str {
        match self {
            Family::Rapoo => "Rapoo",
            Family::Mchose => "MCHOSE",
        }
    }

    /// Optional device-kind hint for `model::kind_from_usages`.
    pub fn kind_hint(self) -> Option<DeviceKind> {
        match self {
            Family::Rapoo => None,
            Family::Mchose => Some(DeviceKind::Headset),
        }
    }
}

/// A discovered HID battery device ready to be opened by its family reader.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoundDevice {
    pub info: DeviceInfo,
    pub family: Family,
    pub path: CString,
}

/// Build the stable `hid:<family>:<VID>:<PID>` device identifier.
pub fn device_id(family: Family, vid: u16, pid: u16) -> DeviceId {
    DeviceId::new(&format!("hid:{}:{vid:04X}:{pid:04X}", family.id_prefix()))
}

/// Match a single HID collection's `(vid, usage_page, usage)` to a known battery family.
pub fn match_family(vid: u16, usage_page: u16, usage: u16) -> Option<Family> {
    if vid == rapoo::VID && usage_page == rapoo::USAGE_PAGE && usage == rapoo::USAGE {
        Some(Family::Rapoo)
    } else if vid == mchose::VID && usage_page == mchose::USAGE_PAGE && usage == mchose::USAGE {
        Some(Family::Mchose)
    } else {
        None
    }
}

struct DeviceGroup<'a> {
    matched: Option<(Family, usize, Option<&'a str>)>,
    usages: Vec<(u16, u16)>,
    fallback_product: Option<&'a str>,
}

fn clean_product(product: Option<&str>) -> Option<&str> {
    product.map(str::trim).filter(|s| !s.is_empty())
}

fn classify<'a>(
    collections: &[(u16, u16, u16, u16, Option<&'a str>)],
) -> Vec<(DeviceInfo, Family, usize)> {
    let mut groups: BTreeMap<(u16, u16), DeviceGroup<'a>> = BTreeMap::new();

    for (idx, &(vid, pid, usage_page, usage, product)) in collections.iter().enumerate() {
        let group = groups.entry((vid, pid)).or_insert_with(|| DeviceGroup {
            matched: None,
            usages: Vec::new(),
            fallback_product: None,
        });

        group.usages.push((usage_page, usage));
        let clean = clean_product(product);
        if group.fallback_product.is_none() && clean.is_some() {
            group.fallback_product = clean;
        }
        if group.matched.is_none() {
            if let Some(family) = match_family(vid, usage_page, usage) {
                group.matched = Some((family, idx, clean));
            }
        }
    }

    let mut found = Vec::new();
    for ((vid, pid), group) in groups {
        let Some((family, idx, matched_product)) = group.matched else {
            continue;
        };

        let name = matched_product
            .or(group.fallback_product)
            .unwrap_or_else(|| family.default_name())
            .to_string();
        let kind = model::kind_from_usages(&group.usages, family.kind_hint());
        let info = DeviceInfo {
            id: device_id(family, vid, pid),
            kind,
            name,
            model: String::new(),
        };
        found.push((info, family, idx));
    }

    found
}

/// Pure classification helper over `(vid, pid, usage_page, usage, product)` tuples.
///
/// Groups collections by `(vid, pid)`, keeps at most one entry per `(vid, pid)` whose
/// collections match a known family, infers `DeviceKind` across all collections of that
/// `(vid, pid)`, and falls back to `"Rapoo"` / `"MCHOSE"` when the product string is empty.
pub fn discover_from_collections(
    collections: &[(u16, u16, u16, u16, Option<&str>)],
) -> Vec<(DeviceInfo, Family)> {
    classify(collections)
        .into_iter()
        .map(|(info, family, _)| (info, family))
        .collect()
}

/// Scan the current `HidApi` device list and return one `FoundDevice` per recognized `(vid, pid)`.
pub fn scan(api: &HidApi) -> Vec<FoundDevice> {
    let raw: Vec<_> = api.device_list().collect();
    let tuples: Vec<(u16, u16, u16, u16, Option<&str>)> = raw
        .iter()
        .map(|d| {
            (
                d.vendor_id(),
                d.product_id(),
                d.usage_page(),
                d.usage(),
                d.product_string(),
            )
        })
        .collect();

    classify(&tuples)
        .into_iter()
        .map(|(info, family, idx)| FoundDevice {
            info,
            family,
            path: raw[idx].path().to_owned(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn match_family_covers_both_families_wrong_usage_and_wrong_vid() {
        assert_eq!(match_family(0x24AE, 0xFF00, 0x0002), Some(Family::Rapoo));
        assert_eq!(match_family(0x291D, 0xFF90, 0x0001), Some(Family::Mchose));

        // Wrong usage page / usage for known VIDs.
        assert_eq!(match_family(0x24AE, 0xFF00, 0x0001), None);
        assert_eq!(match_family(0x24AE, 0xFF90, 0x0001), None);
        assert_eq!(match_family(0x24AE, 0x0001, 0x0002), None);
        assert_eq!(match_family(0x291D, 0xFF90, 0x0002), None);
        assert_eq!(match_family(0x291D, 0xFF00, 0x0002), None);
        assert_eq!(match_family(0x291D, 0x000B, 0x0001), None);

        // Wrong VID with matching battery usages.
        assert_eq!(match_family(0x046D, 0xFF00, 0x0002), None);
        assert_eq!(match_family(0x1234, 0xFF90, 0x0001), None);
    }

    #[test]
    fn discover_selects_kind_name_and_dedups_per_vid_pid() {
        let collections = [
            // Rapoo VT7 mouse: mouse + keyboard + consumer + duplicate FF00:0002 collections.
            (0x24AE, 0x1413, 0x0001, 0x0002, Some("Rapoo VT7")),
            (0x24AE, 0x1413, 0x0001, 0x0006, Some("Rapoo VT7")),
            (0x24AE, 0x1413, 0x000C, 0x0001, Some("Rapoo VT7")),
            (0x24AE, 0x1413, 0xFF00, 0x0002, Some("Rapoo VT7")),
            (0x24AE, 0x1413, 0xFF00, 0x0002, Some("Rapoo VT7")),
            // MCHOSE V9 PRO headset: telephony + vendor battery + even a mouse usage; hint wins.
            (0x291D, 0x385D, 0x0001, 0x0002, Some("MCHOSE V9 PRO")),
            (0x291D, 0x385D, 0x000B, 0x0001, Some("MCHOSE V9 PRO")),
            (0x291D, 0x385D, 0xFF90, 0x0001, Some("MCHOSE V9 PRO")),
            // Unknown vendor with Rapoo-shaped usage must be ignored silently.
            (0x3151, 0x4015, 0x0001, 0x0006, Some("Akko Keyboard")),
            (0x3151, 0x4015, 0xFF00, 0x0002, Some("Akko Keyboard")),
        ];

        let found = discover_from_collections(&collections);
        assert_eq!(found.len(), 2);

        assert_eq!(found[0].1, Family::Rapoo);
        assert_eq!(found[0].0.id, DeviceId::new("hid:rapoo:24AE:1413"));
        assert_eq!(found[0].0.kind, DeviceKind::Mouse);
        assert_eq!(found[0].0.name, "Rapoo VT7");
        assert_eq!(found[0].0.model, "");

        assert_eq!(found[1].1, Family::Mchose);
        assert_eq!(found[1].0.id, DeviceId::new("hid:mchose:291D:385D"));
        assert_eq!(found[1].0.kind, DeviceKind::Headset);
        assert_eq!(found[1].0.name, "MCHOSE V9 PRO");
        assert_eq!(found[1].0.model, "");
    }

    #[test]
    fn discover_falls_back_to_family_name_and_handles_keyboard_other_and_hex_padding() {
        let collections = [
            // Rapoo keyboard with empty product string and small PID -> zero-padded uppercase hex.
            (0x24AE, 0x00AB, 0x0001, 0x0006, Some("")),
            (0x24AE, 0x00AB, 0xFF00, 0x0002, None),
            // Rapoo device with only vendor collection -> Other, sibling product string used.
            (0x24AE, 0x2000, 0xFF00, 0x0001, Some("  Rapoo Receiver  ")),
            (0x24AE, 0x2000, 0xFF00, 0x0002, None),
            // MCHOSE device with whitespace-only product string -> "MCHOSE" fallback, Headset hint.
            (0x291D, 0x0005, 0xFF90, 0x0001, Some("   ")),
        ];

        let found = discover_from_collections(&collections);
        assert_eq!(found.len(), 3);

        assert_eq!(found[0].0.id, DeviceId::new("hid:rapoo:24AE:00AB"));
        assert_eq!(found[0].0.kind, DeviceKind::Keyboard);
        assert_eq!(found[0].0.name, "Rapoo");

        assert_eq!(found[1].0.id, DeviceId::new("hid:rapoo:24AE:2000"));
        assert_eq!(found[1].0.kind, DeviceKind::Other);
        assert_eq!(found[1].0.name, "Rapoo Receiver");

        assert_eq!(found[2].0.id, DeviceId::new("hid:mchose:291D:0005"));
        assert_eq!(found[2].0.kind, DeviceKind::Headset);
        assert_eq!(found[2].0.name, "MCHOSE");
    }
}
