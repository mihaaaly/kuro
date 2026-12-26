//! Pure-Rust audio/video metadata probing with bounded reads.
//!
//! Playback is intentionally out of scope: media files are shown as metadata
//! (format, duration, codecs, dimensions, common tags) inside the terminal.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

use crate::fs::format_size;

use super::{PreviewContent, Previewer};

/// Audio extensions presented as metadata.
pub const AUDIO_EXTENSIONS: &[&str] = &[
    "mp3", "flac", "wav", "wave", "ogg", "oga", "opus", "m4a", "aac", "aiff", "aif", "wma", "mka",
];

/// Video extensions presented as metadata.
pub const VIDEO_EXTENSIONS: &[&str] = &[
    "mp4", "m4v", "mkv", "webm", "avi", "mov", "flv", "wmv", "mpg", "mpeg", "ogv", "3gp",
];

/// Maximum header bytes read for probing.
const MAX_HEADER_BYTES: usize = 512 * 1024;
/// Maximum `moov` atom bytes read for MP4.
const MAX_MP4_MOOV_BYTES: usize = 4 * 1024 * 1024;
/// Maximum tail bytes read for OGG/ID3v1 scanning.
const MAX_TAIL_BYTES: usize = 128 * 1024;

/// Metadata probed from an audio or video file.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MediaInfo {
    pub is_video: bool,
    pub container: String,
    pub duration_secs: Option<f64>,
    pub bitrate_bps: Option<u64>,
    pub sample_rate: Option<u32>,
    pub channels: Option<u8>,
    pub bits_per_sample: Option<u16>,
    pub audio_codec: Option<String>,
    pub video_codec: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub year: Option<String>,
    pub track: Option<String>,
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // non-negative finite media duration/bitrate
fn f64_to_u64(value: f64) -> u64 {
    if !value.is_finite() || value <= 0.0 {
        0
    } else {
        value as u64
    }
}

impl MediaInfo {
    pub fn label(&self) -> &'static str {
        if self.is_video { "Video" } else { "Audio" }
    }

    pub fn format_duration(seconds: f64) -> String {
        if !seconds.is_finite() || seconds < 0.0 {
            return "unknown".to_string();
        }
        let total = f64_to_u64(seconds.round());
        let hours = total / 3600;
        let minutes = (total % 3600) / 60;
        let secs = total % 60;
        if hours > 0 {
            format!("{hours}:{minutes:02}:{secs:02}")
        } else {
            format!("{minutes}:{secs:02}")
        }
    }

    /// Human-readable detail lines for the preview pane and details modal.
    pub fn detail_lines(&self) -> Vec<String> {
        let mut lines = vec![format!("Container: {}", self.container)];
        if let Some(codec) = &self.video_codec {
            lines.push(format!("Video codec: {codec}"));
        }
        if let Some(codec) = &self.audio_codec {
            lines.push(format!("Audio codec: {codec}"));
        }
        if let (Some(width), Some(height)) = (self.width, self.height) {
            lines.push(format!("Dimensions: {width}x{height}"));
        }
        if let Some(duration) = self.duration_secs {
            lines.push(format!("Duration: {}", Self::format_duration(duration)));
        }
        if let Some(bitrate) = self.bitrate_bps {
            lines.push(format!("Bitrate: {:.0} kbps", bitrate as f64 / 1000.0));
        }
        if let Some(sample_rate) = self.sample_rate {
            let bits = self
                .bits_per_sample
                .map(|bits| format!(" / {bits} bit"))
                .unwrap_or_default();
            let channels = self
                .channels
                .map(|channels| format!(" / {channels} ch"))
                .unwrap_or_default();
            lines.push(format!("Audio: {sample_rate} Hz{bits}{channels}"));
        }
        if let Some(title) = &self.title {
            lines.push(format!("Title: {title}"));
        }
        if let Some(artist) = &self.artist {
            lines.push(format!("Artist: {artist}"));
        }
        if let Some(album) = &self.album {
            lines.push(format!("Album: {album}"));
        }
        if let Some(year) = &self.year {
            lines.push(format!("Year: {year}"));
        }
        if let Some(track) = &self.track {
            lines.push(format!("Track: {track}"));
        }
        lines
    }
}

pub fn extension_of(path: &Path) -> Option<String> {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase)
}

pub fn is_audio_path(path: &Path) -> bool {
    extension_of(path).is_some_and(|ext| AUDIO_EXTENSIONS.contains(&ext.as_str()))
}

pub fn is_video_path(path: &Path) -> bool {
    extension_of(path).is_some_and(|ext| VIDEO_EXTENSIONS.contains(&ext.as_str()))
}

pub fn is_media_path(path: &Path) -> bool {
    is_audio_path(path) || is_video_path(path)
}

/// Probes `path` without reading the whole file.
pub fn probe_media(path: &Path) -> io::Result<MediaInfo> {
    let metadata = std::fs::metadata(path)?;
    if !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    let file_size = metadata.len();
    if file_size == 0 {
        return Ok(MediaInfo {
            is_video: is_video_path(path),
            container: container_name(path),
            ..MediaInfo::default()
        });
    }
    let mut file = File::open(path)?;
    let header_len =
        usize::try_from(file_size.min(MAX_HEADER_BYTES as u64)).unwrap_or(MAX_HEADER_BYTES);
    let mut header = vec![0u8; header_len];
    file.read_exact(&mut header)?;

    let info = if header.starts_with(b"RIFF") && header.len() >= 12 && &header[8..12] == b"WAVE" {
        probe_wav(&header, file_size)
    } else if header.starts_with(b"fLaC") {
        probe_flac(&header, file_size)
    } else if header.starts_with(b"OggS") {
        let tail = read_tail(&mut file, file_size)?;
        probe_ogg(&header, &tail, file_size)
    } else if header.starts_with(b"RIFF") && header.len() >= 12 && &header[8..12] == b"AVI " {
        probe_avi(&header, file_size)
    } else if header.starts_with(b"\x1a\x45\xdf\xa3") {
        probe_ebml(&header, file_size)
    } else if header.starts_with(b"ID3")
        || (header.len() >= 2 && header[0] == 0xff && header[1] & 0xe0 == 0xe0)
        || extension_of(path).is_some_and(|ext| ext == "mp3")
    {
        let tail = read_tail(&mut file, file_size)?;
        probe_mp3(&header, &tail, file_size)
    } else if looks_like_mp4(path, &header) {
        let moov = read_mp4_moov(&mut file, file_size)?;
        probe_mp4(&header, &moov, file_size)
    } else {
        MediaInfo {
            is_video: is_video_path(path),
            container: container_name(path),
            ..MediaInfo::default()
        }
    };
    let mut info = info;
    if is_video_path(path) {
        info.is_video = true;
    }
    if info.container.is_empty() {
        info.container = container_name(path);
    }
    Ok(info)
}

fn container_name(path: &Path) -> String {
    match extension_of(path).as_deref() {
        Some("mp3") => "MP3".to_string(),
        Some("flac") => "FLAC".to_string(),
        Some("wav" | "wave") => "WAV".to_string(),
        Some("ogg" | "oga") => "OGG".to_string(),
        Some("opus") => "Ogg Opus".to_string(),
        Some("m4a" | "mp4" | "m4v" | "mov") => "MP4".to_string(),
        Some("mkv") => "Matroska".to_string(),
        Some("webm") => "WebM".to_string(),
        Some("avi") => "AVI".to_string(),
        Some(ext) => ext.to_ascii_uppercase(),
        None => "Media".to_string(),
    }
}

fn read_tail(file: &mut File, file_size: u64) -> io::Result<Vec<u8>> {
    let tail_len = file_size.min(MAX_TAIL_BYTES as u64);
    if tail_len == 0 {
        return Ok(Vec::new());
    }
    file.seek(SeekFrom::Start(file_size - tail_len))?;
    let mut tail = vec![0u8; usize::try_from(tail_len).unwrap_or(MAX_TAIL_BYTES)];
    file.read_exact(&mut tail)?;
    Ok(tail)
}

fn read_u16_le(bytes: &[u8], offset: usize) -> Option<u16> {
    bytes
        .get(offset..offset + 2)
        .map(|slice| u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32_le(bytes: &[u8], offset: usize) -> Option<u32> {
    bytes
        .get(offset..offset + 4)
        .map(|slice| u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_u32_be(bytes: &[u8], offset: usize) -> Option<u32> {
    bytes
        .get(offset..offset + 4)
        .map(|slice| u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn probe_wav(header: &[u8], file_size: u64) -> MediaInfo {
    let mut info = MediaInfo {
        container: "WAV".to_string(),
        ..MediaInfo::default()
    };
    let mut offset = 12usize;
    let mut byte_rate = None;
    while offset + 8 <= header.len() {
        let id = &header[offset..offset + 4];
        let size = read_u32_le(header, offset + 4).unwrap_or(0) as usize;
        let body = offset + 8;
        match id {
            b"fmt " if body + 16 <= header.len() => {
                let format = read_u16_le(header, body).unwrap_or(1);
                info.audio_codec = Some(
                    match format {
                        1 => "PCM",
                        3 => "IEEE float",
                        6 => "A-law",
                        7 => "mu-law",
                        0x55 => "MP3",
                        0xff => "AAC",
                        _ => "Unknown",
                    }
                    .to_string(),
                );
                info.channels = read_u16_le(header, body + 2).and_then(|v| u8::try_from(v).ok());
                info.sample_rate = read_u32_le(header, body + 4);
                byte_rate = read_u32_le(header, body + 8);
                info.bits_per_sample = read_u16_le(header, body + 14);
            }
            b"data" => {
                let data_size = (size as u64).min(file_size.saturating_sub(body as u64));
                if let Some(rate) = byte_rate
                    && rate > 0
                {
                    info.duration_secs = Some(data_size as f64 / rate as f64);
                    info.bitrate_bps = Some(u64::from(rate) * 8);
                }
                break;
            }
            _ => {}
        }
        offset = body.saturating_add(size).saturating_add(size % 2);
        if size == 0 {
            break;
        }
    }
    info
}

fn probe_flac(header: &[u8], file_size: u64) -> MediaInfo {
    let mut info = MediaInfo {
        container: "FLAC".to_string(),
        audio_codec: Some("FLAC".to_string()),
        ..MediaInfo::default()
    };
    let mut offset = 4usize;
    let mut blocks = 0;
    while offset + 4 <= header.len() && blocks < 32 {
        let block_type = header[offset] & 0x7f;
        let last = header[offset] & 0x80 != 0;
        let length = ((header[offset + 1] as usize) << 16)
            | ((header[offset + 2] as usize) << 8)
            | header[offset + 3] as usize;
        let body = offset + 4;
        if body + length > header.len() {
            break;
        }
        let data = &header[body..body + length];
        if block_type == 0 && data.len() >= 34 {
            let packed = data[10..18].to_vec();
            let value = u64::from_be_bytes(packed.try_into().unwrap());
            let sample_rate = u32::try_from((value >> 44) & 0x000f_ffff).unwrap_or(0);
            let channels = u8::try_from(((value >> 41) & 0x7) + 1).unwrap_or(0);
            let bits = u16::try_from(((value >> 36) & 0x1f) + 1).unwrap_or(0);
            let total_samples = value & 0x0000_000f_ffff_ffff;
            info.sample_rate = Some(sample_rate);
            info.channels = Some(channels);
            info.bits_per_sample = Some(bits);
            if sample_rate > 0 && total_samples > 0 {
                let duration = total_samples as f64 / f64::from(sample_rate);
                info.duration_secs = Some(duration);
                if duration > 0.0 {
                    info.bitrate_bps = Some(f64_to_u64(file_size as f64 * 8.0 / duration));
                }
            }
        } else if block_type == 4 {
            parse_vorbis_comments(data, &mut info);
        }
        offset = body + length;
        blocks += 1;
        if last {
            break;
        }
    }
    info
}

fn parse_vorbis_comments(data: &[u8], info: &mut MediaInfo) {
    if data.len() < 8 {
        return;
    }
    let vendor_len = read_u32_le(data, 0).unwrap_or(0) as usize;
    let mut offset = 4usize.saturating_add(vendor_len);
    if offset + 4 > data.len() {
        return;
    }
    let count = read_u32_le(data, offset).unwrap_or(0) as usize;
    offset += 4;
    for _ in 0..count.min(64) {
        if offset + 4 > data.len() {
            break;
        }
        let len = read_u32_le(data, offset).unwrap_or(0) as usize;
        offset += 4;
        if offset + len > data.len() {
            break;
        }
        if let Ok(comment) = std::str::from_utf8(&data[offset..offset + len])
            && let Some((key, value)) = comment.split_once('=')
        {
            let value = value.trim().to_string();
            match key.to_ascii_uppercase().as_str() {
                "TITLE" => info.title = Some(value),
                "ARTIST" => info.artist = Some(value),
                "ALBUM" => info.album = Some(value),
                "DATE" => info.year = Some(value),
                "TRACKNUMBER" => info.track = Some(value),
                _ => {}
            }
        }
        offset += len;
    }
}

fn probe_ogg(header: &[u8], tail: &[u8], file_size: u64) -> MediaInfo {
    let mut info = MediaInfo {
        container: "OGG".to_string(),
        ..MediaInfo::default()
    };
    if let Some(pos) = find_subslice(header, b"OpusHead") {
        info.audio_codec = Some("Opus".to_string());
        info.container = "Ogg Opus".to_string();
        info.channels = header.get(pos + 9).copied();
        info.sample_rate = Some(48_000);
    } else if let Some(pos) = find_subslice(header, b"\x01vorbis") {
        info.audio_codec = Some("Vorbis".to_string());
        info.channels = header.get(pos + 11).copied();
        info.sample_rate = read_u32_le(header, pos + 12);
    }
    // Granule position of the last Ogg page gives total samples.
    if let Some(granule) = last_ogg_granule(tail)
        && let Some(rate) = info.sample_rate
        && rate > 0
        && granule > 0
    {
        let duration = granule as f64 / f64::from(rate);
        info.duration_secs = Some(duration);
        if duration > 0.0 {
            info.bitrate_bps = Some(f64_to_u64(file_size as f64 * 8.0 / duration));
        }
    }
    info
}

fn last_ogg_granule(tail: &[u8]) -> Option<u64> {
    let mut idx = tail.len();
    while idx >= 4 {
        if tail[idx - 4..idx] == *b"OggS" {
            let page = &tail[idx - 4..];
            if page.len() >= 14 {
                let granule = u64::from_le_bytes([
                    page[6], page[7], page[8], page[9], page[10], page[11], page[12], page[13],
                ]);
                if granule != u64::MAX {
                    return Some(granule);
                }
            }
        }
        idx -= 1;
    }
    None
}

fn probe_mp3(header: &[u8], tail: &[u8], file_size: u64) -> MediaInfo {
    let mut info = MediaInfo {
        container: "MP3".to_string(),
        audio_codec: Some("MP3".to_string()),
        ..MediaInfo::default()
    };
    let mut audio_start = 0usize;
    if header.starts_with(b"ID3") && header.len() >= 10 {
        let size = ((header[6] as usize & 0x7f) << 21)
            | ((header[7] as usize & 0x7f) << 14)
            | ((header[8] as usize & 0x7f) << 7)
            | (header[9] as usize & 0x7f);
        let tag_end = 10usize.saturating_add(size);
        parse_id3v2(&header[10..header.len().min(tag_end)], &mut info);
        audio_start = tag_end;
    }
    if let Some(frame_pos) = find_mpeg_frame(&header[audio_start.min(header.len())..])
        && let Some(frame) = parse_mpeg_frame(&header[audio_start + frame_pos..])
    {
        info.sample_rate = Some(frame.sample_rate);
        info.channels = Some(frame.channels);
        if frame.bitrate_kbps > 0 {
            let mut audio_bytes = file_size.saturating_sub(audio_start as u64);
            if tail.len() >= 128 && &tail[tail.len() - 128..tail.len() - 125] == b"TAG" {
                parse_id3v1(&tail[tail.len() - 128..], &mut info);
                audio_bytes = audio_bytes.saturating_sub(128);
            }
            let bitrate = u64::from(frame.bitrate_kbps) * 1000;
            info.bitrate_bps = Some(bitrate);
            if bitrate > 0 {
                info.duration_secs = Some(audio_bytes as f64 * 8.0 / bitrate as f64);
            }
        }
    } else if tail.len() >= 128 && &tail[tail.len() - 128..tail.len() - 125] == b"TAG" {
        parse_id3v1(&tail[tail.len() - 128..], &mut info);
    }
    info
}

struct MpegFrame {
    bitrate_kbps: u32,
    sample_rate: u32,
    channels: u8,
}

fn find_mpeg_frame(bytes: &[u8]) -> Option<usize> {
    if bytes.len() < 4 {
        return None;
    }
    (0..bytes.len() - 3).find(|&idx| bytes[idx] == 0xff && bytes[idx + 1] & 0xe0 == 0xe0)
}

fn parse_mpeg_frame(bytes: &[u8]) -> Option<MpegFrame> {
    if bytes.len() < 4 {
        return None;
    }
    let b1 = bytes[1];
    let b2 = bytes[2];
    let version_bits = (b1 >> 3) & 0x3;
    let layer_bits = (b1 >> 1) & 0x3;
    let bitrate_index = ((b2 >> 4) & 0xf) as usize;
    let sample_index = ((b2 >> 2) & 0x3) as usize;
    if version_bits == 1 || layer_bits == 0 || bitrate_index == 0 || bitrate_index == 0xf {
        return None;
    }
    let sample_rates_v1 = [44_100u32, 48_000, 32_000];
    let mut sample_rate = *sample_rates_v1.get(sample_index)?;
    if version_bits == 2 {
        sample_rate /= 2;
    } else if version_bits == 0 {
        sample_rate /= 4;
    }
    let bitrate_kbps = if layer_bits == 1 {
        // Layer III.
        const V1_L3: [u32; 16] = [
            0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 0,
        ];
        const V2_L3: [u32; 16] = [
            0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160, 0,
        ];
        if version_bits == 3 {
            V1_L3[bitrate_index]
        } else {
            V2_L3[bitrate_index]
        }
    } else {
        const V1_L2: [u32; 16] = [
            0, 32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384, 0,
        ];
        V1_L2[bitrate_index]
    };
    let channel_mode = (bytes[3] >> 6) & 0x3;
    Some(MpegFrame {
        bitrate_kbps,
        sample_rate,
        channels: if channel_mode == 3 { 1 } else { 2 },
    })
}

fn parse_id3v2(tag: &[u8], info: &mut MediaInfo) {
    let mut offset = 0usize;
    while offset + 10 <= tag.len() {
        let id = &tag[offset..offset + 4];
        if !id
            .iter()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
        {
            break;
        }
        let size = ((tag[offset + 4] as usize) << 24)
            | ((tag[offset + 5] as usize) << 16)
            | ((tag[offset + 6] as usize) << 8)
            | (tag[offset + 7] as usize);
        let body = offset + 10;
        if size == 0 || body + size > tag.len() {
            break;
        }
        let frame = &tag[body..body + size];
        if let Some(text) = decode_id3_text(frame) {
            match id {
                b"TIT2" => info.title = Some(text),
                b"TPE1" => info.artist = Some(text),
                b"TALB" => info.album = Some(text),
                b"TDRC" | b"TYER" => info.year = Some(text),
                b"TRCK" => info.track = Some(text),
                _ => {}
            }
        }
        offset = body + size;
    }
}

fn decode_id3_text(frame: &[u8]) -> Option<String> {
    let encoding = *frame.first()?;
    let payload = &frame[1..];
    let text = match encoding {
        0 | 3 => String::from_utf8_lossy(payload).into_owned(),
        1 | 2 => {
            let (text, _, _) = encoding_rs::UTF_16LE.decode(payload);
            text.into_owned()
        }
        _ => return None,
    };
    let trimmed = text.trim_matches('\0').trim().to_string();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

fn parse_id3v1(tag: &[u8], info: &mut MediaInfo) {
    if tag.len() < 128 || &tag[0..3] != b"TAG" {
        return;
    }
    let field = |start: usize, len: usize| {
        let text = String::from_utf8_lossy(&tag[start..start + len])
            .trim_matches('\0')
            .trim()
            .to_string();
        if text.is_empty() { None } else { Some(text) }
    };
    if info.title.is_none() {
        info.title = field(3, 30);
    }
    if info.artist.is_none() {
        info.artist = field(33, 30);
    }
    if info.album.is_none() {
        info.album = field(63, 30);
    }
    if info.year.is_none() {
        info.year = field(93, 4);
    }
}

fn looks_like_mp4(path: &Path, header: &[u8]) -> bool {
    if header.len() >= 12 {
        let major = &header[4..8];
        if matches!(major, b"ftyp" | b"moov" | b"mdat" | b"free" | b"wide") {
            return true;
        }
    }
    extension_of(path)
        .is_some_and(|ext| matches!(ext.as_str(), "mp4" | "m4a" | "m4v" | "mov" | "3gp"))
}

fn read_mp4_moov(file: &mut File, file_size: u64) -> io::Result<Vec<u8>> {
    file.seek(SeekFrom::Start(0))?;
    let mut pos = 0u64;
    for _ in 0..64 {
        if pos + 8 > file_size {
            break;
        }
        file.seek(SeekFrom::Start(pos))?;
        let mut header = [0u8; 16];
        let read = file.read(&mut header)?;
        if read < 8 {
            break;
        }
        let size32 = read_u32_be(&header, 0).unwrap_or(0);
        let box_type = &header[4..8];
        let (size, header_len) = if size32 == 1 {
            if read < 16 {
                break;
            }
            let size64 = u64::from_be_bytes(header[8..16].try_into().unwrap());
            (size64, 16u64)
        } else if size32 == 0 {
            (file_size.saturating_sub(pos), 8u64)
        } else {
            (u64::from(size32), 8u64)
        };
        if size < header_len {
            break;
        }
        if box_type == b"moov" {
            let body_len = size.saturating_sub(header_len);
            let want = usize::try_from(body_len.min(MAX_MP4_MOOV_BYTES as u64))
                .unwrap_or(MAX_MP4_MOOV_BYTES);
            file.seek(SeekFrom::Start(pos + header_len))?;
            let mut moov = vec![0u8; want];
            file.read_exact(&mut moov)?;
            return Ok(moov);
        }
        pos = pos.saturating_add(size);
    }
    Ok(Vec::new())
}

fn probe_mp4(header: &[u8], moov: &[u8], file_size: u64) -> MediaInfo {
    let mut info = MediaInfo {
        container: "MP4".to_string(),
        ..MediaInfo::default()
    };
    let mut timescale = None;
    let mut duration_units = None;
    if let Some(mvhd) = find_subslice(moov, b"mvhd") {
        let body = &moov[mvhd + 4..];
        if let Some(version) = body.first().copied() {
            if version == 1 {
                timescale = read_u32_be(body, 20);
                duration_units = read_u64_be(body, 24);
            } else {
                timescale = read_u32_be(body, 12);
                duration_units = read_u32_be(body, 16).map(u64::from);
            }
        }
    }
    if let (Some(timescale), Some(duration)) = (timescale, duration_units)
        && timescale > 0
    {
        let duration = duration as f64 / f64::from(timescale);
        info.duration_secs = Some(duration);
        if duration > 0.0 {
            info.bitrate_bps = Some(f64_to_u64(file_size as f64 * 8.0 / duration));
        }
    }
    // Pick codec fourccs from the moov sample descriptions.
    for (fourcc, codec, is_video) in [
        (b"avc1", "H.264/AVC", true),
        (b"hvc1", "H.265/HEVC", true),
        (b"hev1", "H.265/HEVC", true),
        (b"vp09", "VP9", true),
        (b"av01", "AV1", true),
        (b"mp4v", "MPEG-4 Video", true),
        (b"mp4a", "AAC", false),
        (b"alac", "ALAC", false),
        (b"Opus", "Opus", false),
    ] {
        if find_subslice(moov, fourcc).is_some() {
            if is_video && info.video_codec.is_none() {
                info.video_codec = Some(codec.to_string());
            } else if !is_video && info.audio_codec.is_none() {
                info.audio_codec = Some(codec.to_string());
            }
        }
    }
    // Track width/height from the first tkhd box with non-zero dimensions.
    let mut search = 0usize;
    while let Some(pos) = find_subslice(&moov[search..], b"tkhd") {
        let start = search + pos + 4;
        if start >= moov.len() {
            break;
        }
        let version = moov[start];
        let dim_offset = if version == 1 { 88 } else { 76 };
        if let (Some(width), Some(height)) = (
            read_u32_be(&moov[start..], dim_offset),
            read_u32_be(&moov[start..], dim_offset + 4),
        ) {
            let width = width >> 16;
            let height = height >> 16;
            if width > 0 && height > 0 && info.width.is_none() {
                info.width = Some(width);
                info.height = Some(height);
                break;
            }
        }
        search = start;
    }
    let _ = header;
    info
}

fn read_u64_be(bytes: &[u8], offset: usize) -> Option<u64> {
    bytes.get(offset..offset + 8).map(|slice| {
        u64::from_be_bytes([
            slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
        ])
    })
}

fn probe_avi(header: &[u8], file_size: u64) -> MediaInfo {
    let mut info = MediaInfo {
        is_video: true,
        container: "AVI".to_string(),
        ..MediaInfo::default()
    };
    if let Some(pos) = find_subslice(header, b"avih") {
        let body = pos + 8;
        if body + 40 <= header.len() {
            let micros_per_frame = read_u32_le(header, body);
            let total_frames = read_u32_le(header, body + 16);
            info.width = read_u32_le(header, body + 32);
            info.height = read_u32_le(header, body + 36);
            if let (Some(micros), Some(frames)) = (micros_per_frame, total_frames)
                && micros > 0
            {
                let duration = f64::from(micros) * f64::from(frames) / 1_000_000.0;
                info.duration_secs = Some(duration);
                if duration > 0.0 {
                    info.bitrate_bps = Some(f64_to_u64(file_size as f64 * 8.0 / duration));
                }
            }
        }
    }
    if let Some(pos) = find_subslice(header, b"strf") {
        let body = pos + 8;
        if body + 20 <= header.len() {
            let compression = &header[body + 16..body + 20];
            if compression != b"\0\0\0\0"
                && compression != b"    "
                && let Ok(text) = std::str::from_utf8(compression)
            {
                let text = text.trim_matches('\0');
                if !text.is_empty() {
                    info.video_codec = Some(text.to_string());
                }
            }
        }
    }
    info
}

fn probe_ebml(header: &[u8], file_size: u64) -> MediaInfo {
    let mut info = MediaInfo {
        is_video: true,
        container: "Matroska/WebM".to_string(),
        ..MediaInfo::default()
    };
    let mut events = Vec::new();
    parse_ebml_known(header, &mut info, &mut events, 0);
    if let Some(scale) = events.iter().find_map(|item| match item {
        EbmlValue::TimecodeScale(value) => Some(*value),
        _ => None,
    }) && let Some(EbmlValue::Float(duration)) = events.iter().find_map(|item| match item {
        EbmlValue::Float(value) => Some(EbmlValue::Float(*value)),
        _ => None,
    }) {
        let seconds = duration * scale as f64 / 1_000_000_000.0;
        info.duration_secs = Some(seconds);
        if seconds > 0.0 {
            info.bitrate_bps = Some(f64_to_u64(file_size as f64 * 8.0 / seconds));
        }
    }
    info
}

enum EbmlValue {
    TimecodeScale(u64),
    Float(f64),
}

fn parse_ebml_known(bytes: &[u8], info: &mut MediaInfo, events: &mut Vec<EbmlValue>, depth: u8) {
    if depth > 8 {
        return;
    }
    let mut offset = 0usize;
    while offset < bytes.len() {
        let Some((id, id_len)) = read_ebml_id(&bytes[offset..]) else {
            break;
        };
        let Some((size, size_len)) = read_ebml_size(&bytes[offset + id_len..]) else {
            break;
        };
        let body_start = offset + id_len + size_len;
        let body_end = body_start
            .saturating_add(usize::try_from(size).unwrap_or(usize::MAX))
            .min(bytes.len());
        if body_start > bytes.len() {
            break;
        }
        let body = &bytes[body_start..body_end];
        match id {
            // Segment, Info, Tracks, TrackEntry
            0x1853_8067 | 0x1549_a966 | 0x1654_ae6b | 0xae => {
                parse_ebml_known(body, info, events, depth + 1);
            }
            0x2a_d7_b1 => {
                if let Some(value) = read_ebml_uint(body) {
                    events.push(EbmlValue::TimecodeScale(value));
                }
            }
            0x44_89 => {
                if body.len() == 4 {
                    events.push(EbmlValue::Float(f64::from(f32::from_be_bytes(
                        body.try_into().unwrap(),
                    ))));
                } else if body.len() == 8 {
                    events.push(EbmlValue::Float(f64::from_be_bytes(
                        body.try_into().unwrap(),
                    )));
                }
            }
            0xb0 => info.width = read_ebml_uint(body).and_then(|v| u32::try_from(v).ok()),
            0xba => info.height = read_ebml_uint(body).and_then(|v| u32::try_from(v).ok()),
            0x86 => {
                let codec = String::from_utf8_lossy(body).trim_matches('\0').to_string();
                if codec.starts_with('V') {
                    info.video_codec = Some(codec);
                } else if codec.starts_with('A') && info.audio_codec.is_none() {
                    info.audio_codec = Some(codec);
                }
            }
            0xb5 => {
                if body.len() == 8 {
                    let rate = f64::from_be_bytes(body.try_into().unwrap());
                    if rate.is_finite() && rate > 0.0 {
                        info.sample_rate = u32::try_from(f64_to_u64(rate.round())).ok();
                    }
                }
            }
            0x9f => info.channels = read_ebml_uint(body).and_then(|v| u8::try_from(v).ok()),
            _ => {}
        }
        if size == 0 {
            offset = body_start;
        } else {
            offset = body_end;
        }
        if offset <= body_start && offset >= bytes.len() {
            break;
        }
    }
}

fn read_ebml_id(bytes: &[u8]) -> Option<(u32, usize)> {
    let first = *bytes.first()?;
    let len = first.leading_zeros() as usize + 1;
    if len > 4 || bytes.len() < len {
        return None;
    }
    let mut value = 0u32;
    for &byte in &bytes[..len] {
        value = (value << 8) | u32::from(byte);
    }
    Some((value, len))
}

fn read_ebml_size(bytes: &[u8]) -> Option<(u64, usize)> {
    let first = *bytes.first()?;
    let len = first.leading_zeros() as usize + 1;
    if len > 8 || bytes.len() < len {
        return None;
    }
    let mut value = u64::from(first) & ((1u64 << (8 - len)) - 1);
    for &byte in &bytes[1..len] {
        value = (value << 8) | u64::from(byte);
    }
    Some((value, len))
}

fn read_ebml_uint(bytes: &[u8]) -> Option<u64> {
    if bytes.is_empty() || bytes.len() > 8 {
        return None;
    }
    let mut value = 0u64;
    for &byte in bytes {
        value = (value << 8) | u64::from(byte);
    }
    Some(value)
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// Previewer that renders media metadata as text lines.
pub struct MediaPreviewer;

impl Previewer for MediaPreviewer {
    fn can_handle(&self, entry: &crate::fs::FileEntry) -> bool {
        !entry.is_dir && !entry.is_special && is_media_path(&entry.path)
    }

    fn preview(&self, entry: &crate::fs::FileEntry) -> PreviewContent {
        match probe_media(&entry.path) {
            Ok(info) => {
                let mut lines = vec![format!("{} — {}", info.label(), entry.name)];
                lines.extend(info.detail_lines());
                lines.push(format!("File size: {}", format_size(entry.size)));
                let lines = lines.into_iter().map(ratatui::text::Line::raw).collect();
                PreviewContent::Text {
                    lines,
                    truncated: false,
                }
            }
            Err(err) => PreviewContent::Error(format!("{}: {err}", entry.path.display())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn extension_helpers_classify_media() {
        assert!(is_audio_path(Path::new("song.MP3")));
        assert!(is_audio_path(Path::new("track.flac")));
        assert!(is_video_path(Path::new("clip.mp4")));
        assert!(is_media_path(Path::new("movie.mkv")));
        assert!(!is_media_path(Path::new("notes.txt")));
    }

    #[test]
    fn probes_wav_header_metadata() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("tone.wav");
        let mut data = Vec::new();
        data.extend_from_slice(b"RIFF");
        data.extend_from_slice(&36u32.to_le_bytes());
        data.extend_from_slice(b"WAVE");
        data.extend_from_slice(b"fmt ");
        data.extend_from_slice(&16u32.to_le_bytes());
        data.extend_from_slice(&1u16.to_le_bytes()); // PCM
        data.extend_from_slice(&2u16.to_le_bytes()); // channels
        data.extend_from_slice(&44_100u32.to_le_bytes());
        data.extend_from_slice(&176_400u32.to_le_bytes());
        data.extend_from_slice(&4u16.to_le_bytes());
        data.extend_from_slice(&16u16.to_le_bytes());
        data.extend_from_slice(b"data");
        data.extend_from_slice(&176_400u32.to_le_bytes());
        data.extend(std::iter::repeat_n(0u8, 176_400));
        fs::write(&path, data).unwrap();
        let info = probe_media(&path).unwrap();
        assert_eq!(info.container, "WAV");
        assert_eq!(info.audio_codec.as_deref(), Some("PCM"));
        assert_eq!(info.channels, Some(2));
        assert_eq!(info.sample_rate, Some(44_100));
        assert_eq!(info.bits_per_sample, Some(16));
        assert!((info.duration_secs.unwrap() - 1.0).abs() < 0.001);
    }

    #[test]
    fn probes_flac_streaminfo_and_tags() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("track.flac");
        let mut data = vec![b'f', b'L', b'a', b'C'];
        // STREAMINFO block: type 0, length 34.
        data.push(0);
        data.extend_from_slice(&[0, 0, 34]);
        let mut stream = vec![0u8; 34];
        // sample rate 48000, channels 2, bits 16, total samples 96000
        let value: u64 = (48_000u64 << 44) | (1u64 << 41) | (15u64 << 36) | 96_000u64;
        stream[10..18].copy_from_slice(&value.to_be_bytes());
        data.extend_from_slice(&stream);
        // VORBIS_COMMENT block with TITLE and ARTIST.
        let mut comments = Vec::new();
        comments.extend_from_slice(&0u32.to_le_bytes());
        comments.extend_from_slice(&2u32.to_le_bytes());
        for entry in ["TITLE=Test Song", "ARTIST=Unit"] {
            comments.extend_from_slice(&u32::try_from(entry.len()).unwrap().to_le_bytes());
            comments.extend_from_slice(entry.as_bytes());
        }
        data.push(0x84);
        let len = u32::try_from(comments.len()).unwrap();
        data.extend_from_slice(&[
            ((len >> 16) & 0xff) as u8,
            ((len >> 8) & 0xff) as u8,
            (len & 0xff) as u8,
        ]);
        data.extend_from_slice(&comments);
        fs::write(&path, data).unwrap();

        let info = probe_media(&path).unwrap();
        assert_eq!(info.container, "FLAC");
        assert_eq!(info.sample_rate, Some(48_000));
        assert_eq!(info.channels, Some(2));
        assert_eq!(info.bits_per_sample, Some(16));
        assert!((info.duration_secs.unwrap() - 2.0).abs() < 0.001);
        assert_eq!(info.title.as_deref(), Some("Test Song"));
        assert_eq!(info.artist.as_deref(), Some("Unit"));
    }

    #[test]
    fn probes_mp3_frame_and_id3v1() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("song.mp3");
        let mut data = vec![0xff, 0xfb, 0x90, 0x00]; // MPEG1 Layer III 128kbps 44.1kHz
        data.extend(std::iter::repeat_n(0u8, 16_000));
        let mut tag = [0u8; 128];
        tag[0..3].copy_from_slice(b"TAG");
        tag[3..8].copy_from_slice(b"Title");
        tag[33..39].copy_from_slice(b"Artist");
        data.extend_from_slice(&tag);
        fs::write(&path, data).unwrap();
        let info = probe_media(&path).unwrap();
        assert_eq!(info.container, "MP3");
        assert_eq!(info.bitrate_bps, Some(128_000));
        assert_eq!(info.sample_rate, Some(44_100));
        assert_eq!(info.channels, Some(2));
        assert_eq!(info.title.as_deref(), Some("Title"));
        assert_eq!(info.artist.as_deref(), Some("Artist"));
        assert!(info.duration_secs.unwrap() > 1.0);
    }

    #[test]
    fn formats_duration_and_details() {
        assert_eq!(MediaInfo::format_duration(65.4), "1:05");
        assert_eq!(MediaInfo::format_duration(3661.0), "1:01:01");
        let info = MediaInfo {
            container: "WAV".to_string(),
            audio_codec: Some("PCM".to_string()),
            sample_rate: Some(44_100),
            ..MediaInfo::default()
        };
        let lines = info.detail_lines();
        assert!(lines.iter().any(|line| line.contains("PCM")));
        assert!(lines.iter().any(|line| line.contains("44100")));
    }
}
