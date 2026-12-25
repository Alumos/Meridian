//! The whole-film HLS playlist, and timestamps read back from finished segments.

use std::fmt::Write as _;

use super::args::TIMESTAMP_BASE;

const TS_PACKET: usize = 188;
/// A shorter rest is added to the last segment instead of becoming its own.
const SHORTEST_TAIL: f64 = 1.0;

/// Cuts a film of `duration` seconds into segments of `segment` seconds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Plan {
    pub duration: f64,
    pub segment: f64,
    pub count: u32,
}

impl Plan {
    #[must_use]
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // Clamped to a day.
    pub fn new(duration: f64, segment: f64) -> Self {
        let duration = duration.clamp(0.1, 86_400.0);
        let whole = (duration / segment).floor();
        let tail = duration - whole * segment;
        let count = whole + f64::from(u8::from(tail > SHORTEST_TAIL));
        Self {
            duration,
            segment,
            count: (count as u32).max(1),
        }
    }

    /// The segment playing at `secs`.
    #[must_use]
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    pub fn segment_at(&self, secs: f64) -> u32 {
        ((secs.max(0.0) / self.segment) as u32).min(self.count - 1)
    }

    #[must_use]
    pub fn start_of(&self, index: u32) -> f64 {
        f64::from(index) * self.segment
    }

    /// Renders the playlist. `anchor` is a segment whose real start is known: copied video starts
    /// at the key frame before the planned position, and the player has to know where it is.
    #[must_use]
    pub fn render(&self, anchor: Option<(u32, f64)>) -> String {
        let boundary = |index: u32| match anchor {
            _ if index >= self.count => self.duration,
            Some((at, start)) if at > 0 && index <= at => start * f64::from(index) / f64::from(at),
            _ => self.start_of(index),
        };
        let longest = (0..self.count)
            .map(|i| boundary(i + 1) - boundary(i))
            .fold(self.segment, f64::max);
        let mut out = format!(
            "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:{:.0}\n#EXT-X-MEDIA-SEQUENCE:0\n\
             #EXT-X-PLAYLIST-TYPE:VOD\n",
            longest.ceil()
        );
        for index in 0..self.count {
            let length = (boundary(index + 1) - boundary(index)).max(0.001);
            let _ = write!(out, "#EXTINF:{length:.6},\n{index}.ts\n");
        }
        out.push_str("#EXT-X-ENDLIST\n");
        out
    }
}

/// Source position, in seconds, of the first video frame in an MPEG-TS segment.
#[must_use]
pub fn first_video_secs(segment: &[u8]) -> Option<f64> {
    segment.chunks_exact(TS_PACKET).find_map(|packet| {
        if packet[0] != 0x47 || packet[1] & 0x40 == 0 {
            return None;
        }
        let payload = match packet[3] >> 4 & 0b11 {
            0b01 => &packet[4..],
            0b11 => packet.get(5 + usize::from(packet[4])..)?,
            _ => return None,
        };
        let header = payload.get(..14)?;
        let is_video = header[..3] == [0, 0, 1] && header[3] & 0xF0 == 0xE0;
        if !is_video || header[7] & 0x80 == 0 {
            return None;
        }
        let pts = [
            (header[9] >> 1 & 0b111, 30),
            (header[10], 22),
            (header[11] >> 1, 15),
            (header[12], 7),
            (header[13] >> 1, 0),
        ]
        .into_iter()
        .fold(0u64, |pts, (bits, shift)| pts | u64::from(bits) << shift);
        #[allow(clippy::cast_precision_loss)] // 33 bits fit.
        Some(pts as f64 / 90_000.0 - TIMESTAMP_BASE)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lengths(playlist: &str) -> Vec<f64> {
        playlist
            .lines()
            .filter_map(|l| l.strip_prefix("#EXTINF:"))
            .map(|l| l.trim_end_matches(',').parse().unwrap())
            .collect()
    }

    #[test]
    fn covers_the_whole_film_without_a_tiny_tail() {
        let plan = Plan::new(60.4, 4.0);
        assert_eq!(plan.count, 15);
        let all = lengths(&plan.render(None));
        assert_eq!(all.len(), 15);
        assert!((all[14] - 4.4).abs() < 1e-6);
        assert!((all.iter().sum::<f64>() - 60.4).abs() < 1e-4);
        assert_eq!(Plan::new(62.0, 4.0).count, 16);
        assert_eq!(Plan::new(0.5, 4.0).count, 1);
        assert_eq!(plan.segment_at(59.0), 14);
        assert_eq!(plan.segment_at(500.0), 14);
    }

    #[test]
    fn anchors_the_start_segment_where_the_video_really_starts() {
        let plan = Plan::new(60.0, 6.0);
        let all = lengths(&plan.render(Some((3, 13.6))));
        assert!((all[..3].iter().sum::<f64>() - 13.6).abs() < 1e-4);
        assert!((all[3] - 10.4).abs() < 1e-4);
        assert!((all.iter().sum::<f64>() - 60.0).abs() < 1e-4);
        assert!(all.iter().all(|l| *l > 0.0));
    }

    #[test]
    fn reads_the_first_video_timestamp() {
        let pts: u64 = 90_000 * 25; // 25 s, of which 10 s are the base
        let byte = |v: u64| u8::try_from(v & 0xFF).unwrap();
        let mut packet = vec![0x47, 0x41, 0x00, 0x30, 1, 0];
        packet.extend([0, 0, 1, 0xE0, 0, 0, 0x80, 0x80, 5]);
        packet.extend([
            0x21 | byte(pts >> 30) << 1,
            byte(pts >> 22),
            byte(pts >> 15) << 1 | 1,
            byte(pts >> 7),
            byte(pts) << 1 | 1,
        ]);
        packet.resize(TS_PACKET, 0xFF);
        let mut segment = vec![0x47, 0x40, 0x00, 0x10];
        segment.resize(TS_PACKET, 0);
        segment.extend(packet);
        assert!((first_video_secs(&segment).unwrap() - 15.0).abs() < 1e-6);
        assert_eq!(first_video_secs(&segment[..TS_PACKET]), None);
    }
}
