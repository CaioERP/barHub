//! Hardware investigation CLI: lists a device's HID collections and dumps the
//! input reports of its vendor-defined collections.
//!
//! Usage: hidprobe <vid:pid> [--seconds N] [--query-mchose]

use std::sync::Arc;
use std::time::{Duration, Instant};

use barhub::protocol::{mchose, rapoo};
use hidapi::HidApi;

fn parse_vid_pid(s: &str) -> Option<(u16, u16)> {
    let (v, p) = s.split_once(':')?;
    Some((u16::from_str_radix(v, 16).ok()?, u16::from_str_radix(p, 16).ok()?))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(" ")
}

/// Read-only HidD_GetInputReport on a device path (hidapi's Rust API lacks it on this backend).
fn win_get_input_report(path: &std::ffi::CStr, buf: &mut [u8]) -> Option<usize> {
    use windows::core::HSTRING;
    use windows::Win32::Devices::HumanInterfaceDevice::HidD_GetInputReport;
    use windows::Win32::Foundation::{CloseHandle, GENERIC_READ, GENERIC_WRITE};
    use windows::Win32::Storage::FileSystem::{CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
    let p = HSTRING::from(path.to_string_lossy().as_ref());
    unsafe {
        let h = CreateFileW(&p, (GENERIC_READ | GENERIC_WRITE).0, FILE_SHARE_READ | FILE_SHARE_WRITE, None, OPEN_EXISTING, FILE_FLAGS_AND_ATTRIBUTES(0), None).ok()?;
        let ok = HidD_GetInputReport(h, buf.as_mut_ptr() as *mut _, buf.len() as u32);
        let _ = CloseHandle(h);
        if ok { Some(buf.len()) } else { None }
    }
}

/// Walks a HID report descriptor and returns the standard battery-related usages it declares:
/// Generic Device Controls 0x06:0x20 (Battery Strength), Power Device page 0x84, Battery System page 0x85.
fn standard_battery_usages(desc: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    let mut page: u32 = 0;
    let mut report_id: u32 = 0;
    let mut i = 0;
    while i < desc.len() {
        let b = desc[i];
        if b == 0xFE {
            // Long item: skip.
            let len = *desc.get(i + 1).unwrap_or(&0) as usize;
            i += 3 + len;
            continue;
        }
        let size = match b & 0x03 { 3 => 4, n => n as usize };
        let mut v: u32 = 0;
        for k in 0..size {
            v |= (*desc.get(i + 1 + k).unwrap_or(&0) as u32) << (8 * k);
        }
        match b & 0xFC {
            0x04 => page = v,       // Usage Page
            0x84 => report_id = v,  // Report ID
            0x08 => {
                // Usage (a 4-byte usage carries its own page in the high word).
                let (p, u) = if size == 4 { (v >> 16, v & 0xFFFF) } else { (page, v) };
                if (p == 0x06 && u == 0x20) || p == 0x84 || p == 0x85 {
                    out.push(format!("page {p:02X} usage {u:02X} (report id {report_id:02X})"));
                }
            }
            _ => {}
        }
        i += 1 + size;
    }
    out
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("--scan") {
        // Every HID collection on the machine: does its descriptor declare a standard battery usage?
        let api = HidApi::new().expect("hidapi init");
        for d in api.device_list() {
            let tag = format!(
                "{:04X}:{:04X} {:04X}:{:04X} \"{}\"",
                d.vendor_id(),
                d.product_id(),
                d.usage_page(),
                d.usage(),
                d.product_string().unwrap_or("")
            );
            let Ok(dev) = api.open_path(d.path()) else {
                println!("{tag}: open failed");
                continue;
            };
            let mut buf = [0u8; 4096];
            match dev.get_report_descriptor(&mut buf) {
                Ok(n) => {
                    let hits = standard_battery_usages(&buf[..n]);
                    if hits.is_empty() {
                        println!("{tag}: no standard battery usage");
                    } else {
                        println!("{tag}: BATTERY -> {}", hits.join("; "));
                    }
                }
                Err(e) => println!("{tag}: descriptor error {e}"),
            }
        }
        return;
    }
    let Some((vid, pid)) = args.get(1).and_then(|s| parse_vid_pid(s)) else {
        eprintln!("usage: hidprobe <vid:pid> [--seconds N] [--query-mchose]");
        std::process::exit(2);
    };
    let seconds: u64 = args
        .iter()
        .position(|a| a == "--seconds")
        .and_then(|i| args.get(i + 1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(30);
    let query_mchose = args.iter().any(|a| a == "--query-mchose");

    let api = HidApi::new().expect("hidapi init");
    let infos: Vec<_> = api
        .device_list()
        .filter(|d| d.vendor_id() == vid && d.product_id() == pid)
        .cloned()
        .collect();

    println!("{} collection(s) for {vid:04X}:{pid:04X}", infos.len());
    for d in &infos {
        println!(
            "  page={:04X} usage={:04X} iface={} path={}",
            d.usage_page(),
            d.usage(),
            d.interface_number(),
            d.path().to_string_lossy()
        );
    }

    if args.iter().any(|a| a == "--descriptors") {
        for d in infos.iter().filter(|d| d.usage_page() >= 0xFF00) {
            let tag = format!("{:04X}:{:04X}", d.usage_page(), d.usage());
            let Ok(dev) = api.open_path(d.path()) else {
                println!("[{tag}] open failed");
                continue;
            };
            let mut buf = [0u8; 4096];
            match dev.get_report_descriptor(&mut buf) {
                Ok(n) => println!("[{tag}] descriptor len={n} {}", hex(&buf[..n])),
                Err(e) => println!("[{tag}] descriptor error: {e}"),
            }
        }
        return;
    }

    if args.iter().any(|a| a == "--input-reports") {
        // Read-only: ask each vendor collection for its current input report (HidD_GetInputReport).
        for d in infos.iter().filter(|d| d.usage_page() >= 0xFF00) {
            let tag = format!("{:04X}:{:04X}", d.usage_page(), d.usage());
            for id in 0u8..=0x10 {
                for len in [19usize, 33, 32, 14, 65, 129] {
                    let mut buf = vec![0u8; len];
                    buf[0] = id;
                    if let Some(n) = win_get_input_report(d.path(), &mut buf) {
                        let r = &buf[..n];
                        let dec = rapoo::decode(r).map(|x| format!(" rapoo={x:?}")).unwrap_or_default();
                        println!("[{tag}] input id={id:02X} len={n} {}{dec}", hex(r));
                        break;
                    }
                }
            }
        }
        return;
    }

    if args.iter().any(|a| a == "--features") {
        // Ask every vendor collection for feature reports 0x00..=0x20 and print what answers.
        for d in infos.iter().filter(|d| d.usage_page() >= 0xFF00) {
            let tag = format!("{:04X}:{:04X}", d.usage_page(), d.usage());
            let Ok(dev) = api.open_path(d.path()) else {
                println!("[{tag}] open failed");
                continue;
            };
            for id in 0u8..=0x20 {
                // Windows needs the exact feature report length; try the common sizes.
                for len in [33usize, 65, 9, 17, 20] {
                    let mut buf = vec![0u8; len];
                    buf[0] = id;
                    if let Ok(n) = dev.get_feature_report(&mut buf) {
                        println!("[{tag}] feature id={id:02X} buflen={len} len={n} {}", hex(&buf[..n]));
                        break;
                    }
                }
            }
        }
        return;
    }

    let start = Instant::now();
    let deadline = start + Duration::from_secs(seconds);
    let api = Arc::new(std::sync::Mutex::new(api));
    let mut handles = Vec::new();

    for d in infos.into_iter().filter(|d| d.usage_page() >= 0xFF00) {
        let api = Arc::clone(&api);
        handles.push(std::thread::spawn(move || {
            let tag = format!("{:04X}:{:04X}", d.usage_page(), d.usage());
            let dev = match api.lock().unwrap().open_path(d.path()) {
                Ok(dev) => dev,
                Err(e) => {
                    println!("[{tag}] open failed: {e}");
                    return;
                }
            };
            let is_mchose_ctl = query_mchose && d.usage_page() == mchose::USAGE_PAGE;
            let mut last_query: Option<Instant> = None;
            let mut buf = [0u8; 128];
            while Instant::now() < deadline {
                if is_mchose_ctl && last_query.map_or(true, |t| t.elapsed() >= Duration::from_secs(5)) {
                    let frame = mchose::query_frame();
                    match dev.write(&frame) {
                        Ok(n) => println!("[{tag}] query sent (64-byte frame, wrote {n})"),
                        Err(e64) => {
                            let mut f65 = [0u8; 65];
                            f65[..64].copy_from_slice(&frame);
                            match dev.write(&f65) {
                                Ok(n) => println!("[{tag}] 64-byte write failed ({e64}); 65-byte write ok ({n})"),
                                Err(e65) => println!("[{tag}] query failed: 64 -> {e64}; 65 -> {e65}"),
                            }
                        }
                    }
                    last_query = Some(Instant::now());
                }
                match dev.read_timeout(&mut buf, 500) {
                    Ok(0) => {}
                    Ok(n) => {
                        let r = &buf[..n];
                        let decoded = mchose::decode(r).map(|x| format!(" mchose={x:?}")).unwrap_or_default()
                            + &rapoo::decode(r).map(|x| format!(" rapoo={x:?}")).unwrap_or_default();
                        println!("+{:>7.3}s [{tag}] len={n:>2} {}{decoded}", start.elapsed().as_secs_f64(), hex(r));
                    }
                    Err(e) => {
                        println!("[{tag}] read error: {e}");
                        return;
                    }
                }
            }
        }));
    }
    for h in handles {
        let _ = h.join();
    }
}
