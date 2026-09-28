//! What this client says it can play, which is what decides whether mpv is handed the file
//! or a conversion of it.
//!
//! Claiming too little is the expensive mistake: anything the profile does not admit to is
//! converted, every time, without a word. So the profile claims what mpv really does, which
//! being built on ffmpeg is nearly everything, and narrows only where the viewer asked for
//! less through the quality menu.

use serde_json::{json, Value};

use crate::quality::Quality;

/// The ceiling when nothing was chosen. Jellyfin assumes a few megabits when told nothing,
/// which converts any film worth watching; this is as good as saying "no limit".
const UNLIMITED_BPS: i64 = 1_000_000_000;

/// Sent with every `PlaybackInfo`, rather than registered once for the device, because it
/// changes with the quality menu and one copy is easier to keep right than two.
pub fn profile(quality: Quality) -> Value {
    let bps = bits_per_second(quality);
    json!({
        "Name": super::client::CLIENT,
        "MaxStreamingBitrate": bps,
        "MaxStaticBitrate": bps,
        "MusicStreamingTranscodingBitrate": 1_280_000,
        // No container and no codec, on purpose: empty means "any" to the server. A list
        // would be a list of what silently converts - whatever ffmpeg reads that it left
        // off.
        "DirectPlayProfiles": [{ "Type": "Video" }, { "Type": "Audio" }],
        "TranscodingProfiles": [
            { "Type": "Audio" },
            {
                "Container": "ts",
                "Type": "Video",
                "Protocol": "hls",
                "VideoCodec": "h264,hevc",
                "AudioCodec": "aac,mp3,ac3,opus,flac",
                // Eight rather than the six other clients inherited. This cannot cause a
                // conversion, only cap the sound of one already happening - and at six it
                // quietly cost 7.1 on every one. Downmixing is mpv's business.
                "MaxAudioChannels": "8",
            },
        ],
        "CodecProfiles": codec_profiles(quality),
        "ContainerProfiles": [],
        "ResponseProfiles": [],
        "SubtitleProfiles": subtitle_profiles(),
    })
}

/// The quality ladder, in the unit the server counts in.
pub fn bits_per_second(quality: Quality) -> i64 {
    match quality.rung() {
        Some(rung) => rung.kbps * 1000,
        None => UNLIMITED_BPS,
    }
}

/// A rung is a size as well as a bitrate. The bitrate alone would let a small 4K file
/// through at full size, which is not what choosing 720p means.
fn codec_profiles(quality: Quality) -> Value {
    let Some(rung) = quality.rung() else {
        return json!([]);
    };
    let width = rung
        .resolution
        .split_once('x')
        .map_or("", |(width, _)| width);
    json!([{
        "Type": "Video",
        "Conditions": [
            { "Condition": "LessThanEqual", "Property": "Width", "Value": width, "IsRequired": false },
            { "Condition": "LessThanEqual", "Property": "Height", "Value": rung.height.to_string(), "IsRequired": false },
        ],
    }])
}

/// Text formats either way, since mpv reads them in the file or beside it. Picture formats
/// only inside the file: the server will not hand them out as files of their own, and saying
/// it could makes it convert the video to burn them in.
fn subtitle_profiles() -> Value {
    let text = ["srt", "subrip", "ass", "ssa", "vtt", "webvtt", "sub", "smi"];
    let pictures = ["pgssub", "pgs", "dvdsub", "dvbsub"];
    let mut profiles: Vec<Value> = Vec::new();
    for format in text {
        profiles.push(json!({ "Format": format, "Method": "External" }));
        profiles.push(json!({ "Format": format, "Method": "Embed" }));
    }
    for format in pictures {
        profiles.push(json!({ "Format": format, "Method": "Embed" }));
    }
    Value::Array(profiles)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The one thing that makes everything direct play: nothing narrows the wildcard.
    #[test]
    fn the_file_as_it_stands_is_claimed_whatever_it_is() {
        let profile = profile(Quality::Original);
        for entry in profile["DirectPlayProfiles"].as_array().expect("a list") {
            assert!(entry.get("Container").is_none(), "{entry}");
            assert!(entry.get("VideoCodec").is_none(), "{entry}");
        }
        assert_eq!(profile["MaxStreamingBitrate"], UNLIMITED_BPS);
        assert_eq!(profile["CodecProfiles"], json!([]));
        assert_eq!(profile["TranscodingProfiles"][1]["MaxAudioChannels"], "8");
    }

    #[test]
    fn a_rung_caps_both_the_bitrate_and_the_size() {
        let quality: Quality = "4 Mbps".parse().expect("a rung");
        let rung = *quality.rung().expect("a rung");
        let profile = profile(quality);

        assert_eq!(profile["MaxStreamingBitrate"], rung.kbps * 1000);
        let conditions = &profile["CodecProfiles"][0]["Conditions"];
        assert_eq!(conditions[1]["Property"], "Height");
        assert_eq!(conditions[1]["Value"], rung.height.to_string());
        assert!(rung
            .resolution
            .starts_with(conditions[0]["Value"].as_str().unwrap()));
    }

    /// Offering a picture subtitle as a file of its own is how a server ends up burning it
    /// into a conversion nobody needed.
    #[test]
    fn picture_subtitles_are_only_ever_kept_in_the_file() {
        let profiles = subtitle_profiles();
        let external: Vec<&str> = profiles
            .as_array()
            .unwrap()
            .iter()
            .filter(|p| p["Method"] == "External")
            .filter_map(|p| p["Format"].as_str())
            .collect();
        assert!(external.contains(&"srt"));
        assert!(!external.contains(&"pgssub"), "{external:?}");
    }
}
