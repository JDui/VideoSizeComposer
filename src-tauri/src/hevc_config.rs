//! A narrow fallback for independently encoded HEVC chapters with different hvcC data.
use super::*;

pub(super) fn parameter_signature(source: &str) -> Option<Vec<String>> {
    let trace = command_with_hidden_window(resolve_tool("ffmpeg"))
        .args([
            "-nostdin", "-v", "info", "-i", source, "-map", "0:v:0", "-c:v", "copy",
        ])
        .args([
            "-bsf:v",
            "trace_headers",
            "-frames:v",
            "0",
            "-f",
            "null",
            "-",
        ])
        .stdout(Stdio::null())
        .output()
        .ok()?;
    if !trace.status.success() {
        return None;
    }
    parse_extradata(&String::from_utf8_lossy(&trace.stderr))
}

fn parse_extradata(trace: &str) -> Option<Vec<String>> {
    const SETS: [(&str, &str); 3] = [
        ("Video Parameter Set", "vps_video_parameter_set_id"),
        ("Sequence Parameter Set", "sps_video_parameter_set_id"),
        ("Picture Parameter Set", "pps_pic_parameter_set_id"),
    ];
    let mut signature = Vec::new();
    let (mut set, mut next_bit) = (0usize, 0usize);
    let (mut started, mut stopped) = (false, true);
    let (mut rate, mut size) = (false, false);
    for line in trace.lines() {
        let Some(trace_line) = line.strip_prefix("[trace_headers @ ") else {
            continue;
        };
        let (_, text) = trace_line.split_once("] ")?;
        let text = text.trim();
        // FFmpeg may send one packet through the filter even with -frames:v 0.
        if text.starts_with("Packet:") {
            break;
        }
        if !started {
            started = text == "Extradata";
            continue;
        }
        if SETS.get(set).is_some_and(|(title, _)| text == *title) {
            if !stopped || next_bit % 8 != 0 {
                return None;
            }
            signature.push(text.into());
            set += 1;
            next_bit = 0;
            stopped = false;
            continue;
        }
        let mut row = text.split_ascii_whitespace();
        let offset = row.next()?.parse::<usize>().ok()?;
        let name = row.next()?;
        let bits = row.next()?;
        if set == 0
            || offset != next_bit
            || !name.is_ascii()
            || !bits.bytes().all(|b| matches!(b, b'0' | b'1'))
            || row.next()? != "="
        {
            return None;
        }
        let value = row.next()?.parse::<i64>().ok()?;
        if row.next().is_some() {
            return None;
        }
        next_bit += bits.len();
        if stopped {
            // Exp-Golomb lengths can shift trailing byte padding. Validate every bit.
            if offset % 8 == 0 || name != "rbsp_alignment_zero_bit" || bits != "0" || value != 0 {
                return None;
            }
            continue;
        }
        match offset {
            0 if name == "forbidden_zero_bit" && bits == "0" && value == 0 => {}
            1 if name == "nal_unit_type" && bits.len() == 6 && value == 31 + set as i64 => {}
            7 if name == "nuh_layer_id" && bits.len() == 6 => {}
            13 if name == "nuh_temporal_id_plus1" && bits.len() == 3 => {}
            16 if name == SETS[set - 1].1 => {}
            0..=16 => return None,
            _ => {}
        }
        if name == "rbsp_alignment_zero_bit" {
            return None;
        }
        if name == "rbsp_stop_one_bit" {
            if offset <= 16 || bits != "1" || value != 1 {
                return None;
            }
            stopped = true;
        }
        // HRD describes the delivery rate and coded picture buffer capacity.
        // Keep indices, scales, delays, all other values and the complete NAL order.
        let indexed = |prefix: &str| {
            name.strip_prefix(prefix)
                .and_then(|s| s.strip_suffix(']'))
                .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        };
        let is_rate = indexed("bit_rate_value_minus1[");
        let is_size = indexed("cpb_size_value_minus1[");
        if is_rate || is_size {
            if set == 3 || value < 0 {
                return None;
            }
            rate |= is_rate;
            size |= is_size;
            signature.push(name.to_owned());
        } else {
            signature.push(format!("{name} {bits} = {value}"));
        }
    }
    (set == SETS.len() && stopped && next_bit % 8 == 0 && rate && size).then_some(signature)
}
