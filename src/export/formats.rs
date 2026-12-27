#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    H264,
    H265,
    Ffv1,
    Jpg,
    Heic,
    Webp,
    WebpLossless,
    Png,
}

pub const VIDEO_FORMATS: [Format; 3] = [Format::H264, Format::H265, Format::Ffv1];
pub const PICTURE_FORMATS: [Format; 5] =
    [Format::Jpg, Format::Heic, Format::Webp, Format::WebpLossless, Format::Png];

impl Format {
    pub fn name(self) -> &'static str {
        match self {
            Format::H264 => "MP4 (H.264)",
            Format::H265 => "MP4 (H.265)",
            Format::Ffv1 => "MKV (FFV1)",
            Format::Jpg => "JPG",
            Format::Heic => "HEIC",
            Format::Webp | Format::WebpLossless => "WebP",
            Format::Png => "PNG",
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            Format::H264 => "Plays everywhere. Best choice for most videos.",
            Format::H265 => "Smaller file, needs a newer device.",
            Format::Ffv1 => "Huge file, for archiving or further editing.",
            Format::Jpg => "Opens everywhere. Best choice for most pictures.",
            Format::Heic => "Smallest file, for phones and newer devices.",
            Format::Webp => "Small file, made for websites.",
            Format::WebpLossless => "Bigger file, made for websites.",
            Format::Png => "Biggest file, opens everywhere.",
        }
    }

    pub fn is_lossless(self) -> bool {
        matches!(self, Format::Ffv1 | Format::WebpLossless | Format::Png)
    }

    pub fn extension(self) -> &'static str {
        match self {
            Format::H264 | Format::H265 => "mp4",
            Format::Ffv1 => "mkv",
            Format::Jpg => "jpg",
            Format::Heic => "heic",
            Format::Webp | Format::WebpLossless => "webp",
            Format::Png => "png",
        }
    }
}
