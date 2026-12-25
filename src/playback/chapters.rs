use serde_json::{json, Value};

use super::Segment;

/// Two boundaries this close are the same one, and the file's own wins.
const SAME_SECS: f64 = 0.25;

/// The file's chapters with the marked stretches among them, or `None` where that would
/// change nothing or the list is not one to be sure of handing back whole.
pub(super) fn with_segments(
    native: &Value,
    segments: &[Segment],
    duration_ms: i64,
) -> Option<Vec<Value>> {
    let mut chapters: Vec<(f64, Value)> = native
        .as_array()?
        .iter()
        .map(|chapter| Some((chapter.get("time")?.as_f64()?, chapter.clone())))
        .collect::<Option<_>>()?;
    let had = chapters.len();

    let named = |segment: &Segment| {
        let noun = segment.stretch.noun();
        noun[..1].to_uppercase() + &noun[1..]
    };
    let starts = segments.iter().map(|s| (s.start_ms, named(s)));
    let ends = segments
        .iter()
        .map(|s| (s.end_ms, format!("End {}", named(s))));
    // Starts first: where one stretch follows on from another, what begins is the name.
    for (at_ms, title) in starts.chain(ends) {
        let time = at_ms as f64 / 1000.0;
        let over = duration_ms > 0 && time >= duration_ms as f64 / 1000.0 - SAME_SECS;
        if over
            || chapters
                .iter()
                .any(|(at, _)| (at - time).abs() <= SAME_SECS)
        {
            continue;
        }
        chapters.push((time, json!({ "time": time, "title": title })));
    }

    if chapters.len() == had {
        return None;
    }
    chapters.sort_by(|a, b| a.0.total_cmp(&b.0));
    Some(chapters.into_iter().map(|(_, chapter)| chapter).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::playback::markers::Stretch;

    fn segment(stretch: Stretch, start_ms: i64, end_ms: i64) -> Segment {
        Segment {
            stretch,
            start_ms,
            end_ms,
        }
    }

    #[test]
    fn a_file_with_no_chapters_gets_both_ends_of_every_stretch() {
        let marked = [
            segment(Stretch::Intro, 5_125, 25_250),
            segment(Stretch::Credits, 50_000, 60_000),
        ];
        let chapters = with_segments(&json!([]), &marked, 60_003).expect("chapters");
        assert_eq!(
            json!(chapters),
            json!([
                { "time": 5.125, "title": "Intro" },
                { "time": 25.25, "title": "End Intro" },
                { "time": 50.0, "title": "Credits" },
            ]),
            "the end of the file is not a chapter"
        );
        assert_eq!(
            with_segments(&json!(chapters), &marked, 60_003),
            None,
            "they are added once"
        );
    }

    #[test]
    fn the_files_own_chapters_are_kept_as_they_are() {
        let native = json!([
            { "time": 0.0 },
            { "time": 5.0, "title": "Vorspann" },
            { "time": 40.0, "title": "" },
        ]);
        let marked = [segment(Stretch::Intro, 5_250, 30_000)];
        assert_eq!(
            json!(with_segments(&native, &marked, 0)),
            json!([
                { "time": 0.0 },
                { "time": 5.0, "title": "Vorspann" },
                { "time": 30.0, "title": "End Intro" },
                { "time": 40.0, "title": "" },
            ])
        );
    }

    #[test]
    fn a_stretch_that_follows_on_from_another_names_the_boundary() {
        let marked = [
            segment(Stretch::Recap, 0, 20_000),
            segment(Stretch::Intro, 20_100, 50_000),
        ];
        let titles: Vec<_> = with_segments(&json!([]), &marked, 0)
            .expect("chapters")
            .into_iter()
            .map(|chapter| chapter["title"].clone())
            .collect();
        assert_eq!(titles, ["Recap", "Intro", "End Intro"]);
    }

    #[test]
    fn a_list_that_cannot_be_read_is_left_alone() {
        let marked = [segment(Stretch::Intro, 0, 30_000)];
        for native in [json!(null), json!({}), json!([{ "title": "no time" }])] {
            assert_eq!(with_segments(&native, &marked, 0), None, "{native}");
        }
        assert_eq!(with_segments(&json!([]), &[], 0), None);
    }
}
