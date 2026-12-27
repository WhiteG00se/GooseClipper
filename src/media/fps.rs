/// Frames per second as an exact fraction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fps {
    pub num: u32,
    pub den: u32,
}

/// Rates that phones and cameras only hit approximately.
const COMMON: [Fps; 10] = [
    Fps::new(24000, 1001),
    Fps::new(24, 1),
    Fps::new(25, 1),
    Fps::new(30000, 1001),
    Fps::new(30, 1),
    Fps::new(50, 1),
    Fps::new(60000, 1001),
    Fps::new(60, 1),
    Fps::new(120, 1),
    Fps::new(240, 1),
];

impl Fps {
    pub const DEFAULT: Self = Self::new(30, 1);

    pub const fn new(num: u32, den: u32) -> Self {
        Self { num, den }
    }

    pub fn value(self) -> f64 {
        self.num as f64 / self.den as f64
    }

    /// Parses FFmpeg's `30000/1001`, snapping to the closest common rate.
    pub fn parse(text: &str) -> Option<Self> {
        let (num, den) = text.split_once('/')?;
        let fps = Self::new(num.parse().ok()?, den.parse().ok()?);
        if fps.num == 0 || fps.den == 0 || !(1.0..=250.0).contains(&fps.value()) {
            return None;
        }
        let distance = |c: &Self| (c.value() - fps.value()).abs();
        COMMON
            .into_iter()
            .min_by(|a, b| distance(a).total_cmp(&distance(b)))
            .filter(|c| distance(c) < c.value() * 0.004)
            .or(Some(fps))
    }

    /// For FFmpeg arguments.
    pub fn arg(self) -> String {
        format!("{}/{}", self.num, self.den)
    }

    pub fn label(self) -> String {
        let text = format!("{:.2}", self.value());
        format!("{} fps", text.trim_end_matches('0').trim_end_matches('.'))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_snaps() {
        assert_eq!(Fps::parse("30000/1001"), Some(Fps::new(30000, 1001)));
        assert_eq!(Fps::parse("2997/100"), Some(Fps::new(30000, 1001)));
        assert_eq!(Fps::parse("30/1"), Some(Fps::new(30, 1)));
        assert_eq!(Fps::parse("15/1"), Some(Fps::new(15, 1)));
        assert_eq!(Fps::parse("0/0"), None);
        assert_eq!(Fps::parse("90000/1"), None);
        assert_eq!(Fps::new(30000, 1001).label(), "29.97 fps");
        assert_eq!(Fps::new(60, 1).label(), "60 fps");
    }
}
