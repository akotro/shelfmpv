use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rung {
    pub kbps: i64,
    pub resolution: &'static str,
    pub height: i64,
}

pub const LADDER: [Rung; 8] = [
    Rung {
        kbps: 20_000,
        resolution: "1920x1080",
        height: 1080,
    },
    Rung {
        kbps: 12_000,
        resolution: "1920x1080",
        height: 1080,
    },
    Rung {
        kbps: 8_000,
        resolution: "1920x1080",
        height: 1080,
    },
    Rung {
        kbps: 4_000,
        resolution: "1280x720",
        height: 720,
    },
    Rung {
        kbps: 3_000,
        resolution: "1280x720",
        height: 720,
    },
    Rung {
        kbps: 2_000,
        resolution: "1280x720",
        height: 720,
    },
    Rung {
        kbps: 1_500,
        resolution: "720x480",
        height: 480,
    },
    Rung {
        kbps: 720,
        resolution: "640x360",
        height: 360,
    },
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Quality {
    #[default]
    Original,
    Capped(Rung),
}

impl Quality {
    pub fn rung(&self) -> Option<&Rung> {
        match self {
            Self::Original => None,
            Self::Capped(rung) => Some(rung),
        }
    }

    pub fn converts(&self) -> bool {
        self.rung().is_some()
    }

    pub fn describe(&self) -> String {
        match self.rung() {
            None => "original".into(),
            Some(rung) => format!("{self} {}p", rung.height),
        }
    }

    pub fn lower(&self) -> Option<Self> {
        match self.rung() {
            None => LADDER.first().copied().map(Self::Capped),
            Some(rung) => LADDER
                .iter()
                .find(|next| next.kbps < rung.kbps)
                .copied()
                .map(Self::Capped),
        }
    }

    pub fn higher(&self) -> Option<Self> {
        let rung = self.rung()?;
        Some(
            LADDER
                .iter()
                .rev()
                .find(|next| next.kbps > rung.kbps)
                .copied()
                .map_or(Self::Original, Self::Capped),
        )
    }
}

impl fmt::Display for Quality {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.rung() {
            None => f.write_str("original"),
            Some(rung) if rung.kbps % 1000 == 0 => write!(f, "{} Mbps", rung.kbps / 1000),
            Some(rung) if rung.kbps >= 1000 => {
                write!(f, "{}.{} Mbps", rung.kbps / 1000, (rung.kbps % 1000) / 100)
            }
            Some(rung) => write!(f, "{} kbps", rung.kbps),
        }
    }
}

impl FromStr for Quality {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let cleaned: String = value
            .chars()
            .filter(|c| !c.is_whitespace())
            .flat_map(char::to_lowercase)
            .collect();
        if cleaned.is_empty() || cleaned == "original" || cleaned == "direct" {
            return Ok(Self::Original);
        }

        let kbps = parse_rate(&cleaned).ok_or_else(|| unusable(value))?;
        LADDER
            .iter()
            .find(|rung| rung.kbps == kbps)
            .copied()
            .map(Self::Capped)
            .ok_or_else(|| unusable(value))
    }
}

fn parse_rate(cleaned: &str) -> Option<i64> {
    let (number, scale) = match cleaned.strip_suffix("mbps") {
        Some(number) => (number, 1000.0),
        None => (cleaned.strip_suffix("kbps").unwrap_or(cleaned), 1.0),
    };
    let value: f64 = number.parse().ok()?;
    let kbps = value * scale;
    (kbps > 0.0 && kbps.fract() == 0.0).then_some(kbps as i64)
}

fn unusable(value: &str) -> String {
    let rungs: Vec<String> = LADDER
        .iter()
        .map(|rung| Quality::Capped(*rung).to_string())
        .collect();
    format!(
        "{value:?} is not a quality; it should be original or one of {}",
        rungs.join(", ")
    )
}

impl Serialize for Quality {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for Quality {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_file_itself_asks_for_no_conversion() {
        assert!(!Quality::Original.converts());
        assert!(Quality::Original.rung().is_none());
        assert_eq!(Quality::Original.to_string(), "original");
        assert_eq!(Quality::Original.describe(), "original");
    }

    #[test]
    fn a_ceiling_asks_for_one() {
        let four: Quality = "4 Mbps".parse().expect("a rung");
        assert!(four.converts());
        assert_eq!(four.rung().map(|r| r.resolution), Some("1280x720"));
        assert_eq!(four.to_string(), "4 Mbps");
        assert_eq!(four.describe(), "4 Mbps 720p");
    }

    #[test]
    fn a_rung_is_recognised_however_it_is_written() {
        let four: Quality = "4 Mbps".parse().unwrap();
        for spelling in [
            "4mbps",
            "4 MBPS",
            "4000",
            "4000kbps",
            "4000 kbps",
            " 4 mbps ",
        ] {
            assert_eq!(spelling.parse::<Quality>().unwrap(), four, "{spelling}");
        }
        for spelling in ["original", "ORIGINAL", "direct", ""] {
            assert_eq!(
                spelling.parse::<Quality>().unwrap(),
                Quality::Original,
                "{spelling}"
            );
        }
    }

    #[test]
    fn a_rate_that_is_not_a_rung_is_refused_and_says_what_the_rungs_are() {
        let e = "5 Mbps".parse::<Quality>().expect_err("not a rung");
        assert!(e.contains("not a quality"), "{e}");
        assert!(e.contains("20 Mbps"), "{e}");
        assert!(e.contains("720 kbps"), "{e}");

        for nonsense in ["fast", "-4 Mbps", "4.5 Mbps", "0"] {
            assert!(nonsense.parse::<Quality>().is_err(), "{nonsense}");
        }
    }

    #[test]
    fn a_low_rung_reads_in_kilobits_and_an_odd_one_in_fractions() {
        assert_eq!(
            "720 kbps".parse::<Quality>().unwrap().to_string(),
            "720 kbps"
        );
        assert_eq!("1500".parse::<Quality>().unwrap().to_string(), "1.5 Mbps");
    }

    #[test]
    fn stepping_down_walks_the_ladder_and_stops_at_the_bottom() {
        let mut quality = Quality::Original;
        let mut seen = Vec::new();
        while let Some(next) = quality.lower() {
            quality = next;
            seen.push(quality.to_string());
        }
        assert_eq!(
            seen.len(),
            LADDER.len(),
            "every rung is reachable: {seen:?}"
        );
        assert_eq!(seen.first().unwrap(), "20 Mbps");
        assert_eq!(seen.last().unwrap(), "720 kbps");
        assert!(quality.lower().is_none(), "the bottom is the bottom");
    }

    #[test]
    fn stepping_up_ends_at_the_file_itself() {
        let mut quality: Quality = "720 kbps".parse().unwrap();
        let mut steps = 0;
        while let Some(next) = quality.higher() {
            quality = next;
            steps += 1;
            assert!(steps <= LADDER.len() + 1, "it should not loop");
        }
        assert_eq!(quality, Quality::Original);
        assert_eq!(steps, LADDER.len(), "one step per rung, then the file");
    }

    #[test]
    fn it_is_stored_as_the_words_someone_would_type() {
        let four: Quality = "4 Mbps".parse().unwrap();
        assert_eq!(serde_json::to_string(&four).unwrap(), "\"4 Mbps\"");
        assert_eq!(
            serde_json::to_string(&Quality::Original).unwrap(),
            "\"original\""
        );
        assert_eq!(
            serde_json::from_str::<Quality>("\"4000\"").unwrap(),
            four,
            "read back however it was written"
        );
        assert!(serde_json::from_str::<Quality>("\"5 Mbps\"").is_err());
    }
}
