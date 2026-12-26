//! Anti-risk-control Range `ffprobe` stream inspection engine (`DOC-08` §3).

mod disc;
pub mod ffprobe;
mod native;
mod reader;
mod single_line;

pub use ffprobe::{
    MediaProbeResult, MediaProbeRunner, ProbeLink, audio_label, is_disc_image, parse_ffprobe_json,
};

#[allow(clippy::fn_params_excessive_bools)]
pub(crate) fn classify_hdr_label(
    has_dv: bool,
    has_hdr10_plus: bool,
    has_hdr10: bool,
    has_hlg: bool,
) -> Option<&'static str> {
    match (has_dv, has_hdr10_plus, has_hdr10, has_hlg) {
        (true, true, _, _) => Some("DV HDR10+"),
        (true, false, true, _) => Some("DV HDR10"),
        (true, false, false, _) => Some("DV"),
        (false, true, _, _) => Some("HDR10+"),
        (false, false, true, _) => Some("HDR10"),
        (false, false, false, true) => Some("HLG"),
        _ => None,
    }
}

pub(super) fn be16(b: &[u8], pos: usize) -> Option<u16> {
    Some(u16::from_be_bytes(
        b.get(pos..pos.checked_add(2)?)?.try_into().ok()?,
    ))
}

pub(super) fn be32(b: &[u8], pos: usize) -> Option<u32> {
    Some(u32::from_be_bytes(
        b.get(pos..pos.checked_add(4)?)?.try_into().ok()?,
    ))
}

pub(super) fn be64(b: &[u8], pos: usize) -> Option<u64> {
    Some(u64::from_be_bytes(
        b.get(pos..pos.checked_add(8)?)?.try_into().ok()?,
    ))
}

pub(super) fn is_native_mp4_ext(filename: &str) -> bool {
    filename.rsplit_once('.').is_some_and(|(_, ext)| {
        ext.eq_ignore_ascii_case("mp4")
            || ext.eq_ignore_ascii_case("m4v")
            || ext.eq_ignore_ascii_case("mov")
    })
}
