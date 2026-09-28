//! The menus over a Jellyfin library: its orderings, what it can be narrowed by, and its
//! letters.
//!
//! Plex hands out all three, each at a route of its own, already shaped for the library.
//! Jellyfin hands out only the values some facets can take, so the rest is a table here,
//! written against what the server was seen to honour rather than everything its API
//! accepts. Resolution is asked as a width rather than by `isHd`/`is4K`, whose `false`
//! forms answer with nothing on 12.1 even where the library has plenty that matches.

use anyhow::{Context, Result};

use super::client::{shape, Library, Server, Shape};
use super::wire::{Filters, Filters2};
use crate::event::Refine;
use crate::media::{Choice, Facet, Letter, Listing, Page, PageItems, Sort};

/// One line of a sort menu: what to call it, the `ItemSortBy` it asks for, and whether it
/// is normally wanted newest or most first.
type Ordering = (&'static str, &'static str, bool);

const TITLE: Ordering = ("Title", "SortName", false);
const ADDED: Ordering = ("Date Added", "DateCreated", true);
const RELEASED: Ordering = ("Release Date", "PremiereDate", true);
const YEAR: Ordering = ("Year", "ProductionYear", true);
const RATING: Ordering = ("Rating", "CommunityRating", true);
const CONTENT_RATING: Ordering = ("Content Rating", "OfficialRating", false);
const RANDOM: Ordering = ("Random", "Random", false);

const VIDEOS: &[Ordering] = &[
    TITLE,
    ADDED,
    RELEASED,
    YEAR,
    RATING,
    ("Critic Rating", "CriticRating", true),
    CONTENT_RATING,
    ("Duration", "Runtime", true),
    ("Last Played", "DatePlayed", true),
    ("Plays", "PlayCount", true),
    RANDOM,
];

/// A show is added once and then grows, so when it arrived and when it last had an
/// episode added are both worth ordering by, and are told apart. What was played of a
/// show is its episodes, which is what `SeriesDatePlayed` reads; `DatePlayed` reads the
/// series itself, and answers in no useful order.
const SHOWS: &[Ordering] = &[
    TITLE,
    ADDED,
    ("Latest Episode Added", "DateLastContentAdded", true),
    RELEASED,
    YEAR,
    RATING,
    CONTENT_RATING,
    ("Last Played", "SeriesDatePlayed", true),
    RANDOM,
];

/// A music library lists its artists.
const ARTISTS: &[Ordering] = &[
    TITLE,
    ADDED,
    ("Last Played", "DatePlayed", true),
    ("Plays", "PlayCount", true),
    RANDOM,
];

/// Facets that are the whole of their own choice. The names are ours, and `narrowed`
/// spells each as the query it stands for. Only the positive side of the server's
/// `filters=` flags is offered: they combine as a union, so "not a favourite" cannot be
/// asked for, only "a favourite".
const UNPLAYED: (&str, &str) = ("unplayed", "Unplayed");
const PLAYED: (&str, &str) = ("played", "Played");
const RESUMABLE: (&str, &str) = ("resumable", "In Progress");
const FAVOURITE: (&str, &str) = ("favorite", "Favourites");

/// Facets with values, named by the query parameter they set.
const GENRE: (&str, &str) = ("genreIds", "Genre");
const YEARS: (&str, &str) = ("years", "Year");
const CONTENT_RATINGS: (&str, &str) = ("officialRatings", "Content Rating");
const TAG: (&str, &str) = ("tags", "Tag");
const AUDIO_LANGUAGE: (&str, &str) = ("audioLanguages", "Audio Language");
const SUBTITLE_LANGUAGE: (&str, &str) = ("subtitleLanguages", "Subtitle Language");
const STATUS: (&str, &str) = ("seriesStatus", "Status");
/// Also ours: one parameter cannot say a range, so `narrowed` spells each bucket as the
/// widths that bound it. Buckets rather than flags, so HD and SD cannot both be asked.
const RESOLUTION: (&str, &str) = ("resolution", "Resolution");

/// The resolution buckets, as `(value, label, minWidth, maxWidth)`. Widths rather than
/// heights, because a film cropped to a wide frame keeps its width and loses height.
const RESOLUTIONS: [(&str, &str, Option<&str>, Option<&str>); 3] = [
    ("4k", "4K", Some("3800"), None),
    ("hd", "HD", Some("1200"), Some("3799")),
    ("sd", "SD", None, Some("1199")),
];

/// The numerals and punctuation, which sort before `A`.
const BEFORE_A: &str = "#";

impl Server {
    /// The orderings a library offers, which differ by what it holds.
    pub async fn sorts(&self, section: &str) -> Result<Vec<Sort>> {
        let orderings = match Library::parse(section).collection {
            "tvshows" => SHOWS,
            "music" => ARTISTS,
            _ => VIDEOS,
        };
        Ok(orderings
            .iter()
            .map(|&(label, key, descending)| Sort {
                key: key.into(),
                label: label.into(),
                descending_by_default: descending,
            })
            .collect())
    }

    /// What a library can be narrowed by. A facet with values is offered only where the
    /// library has some: a music library has no content ratings, and a list of none would
    /// be a dead end.
    pub async fn filters(&self, section: &str) -> Result<Vec<Facet>> {
        let library = Library::parse(section);
        let (filters, filters2) = tokio::try_join!(
            self.facet_values::<Filters>(section, "/Items/Filters"),
            self.facet_values::<Filters2>(section, "/Items/Filters2"),
        )?;
        let flag = |(param, label): (&str, &str)| Facet {
            param: param.into(),
            label: label.into(),
            values: None,
        };
        let listed = |(param, label): (&str, &str), any: bool| {
            any.then(|| Facet {
                param: param.into(),
                label: label.into(),
                values: Some(Listing::new(format!("{param}:{section}"))),
            })
        };

        let music = library.collection == "music";
        let shows = library.collection == "tvshows";
        let mut facets = vec![flag(UNPLAYED), flag(PLAYED)];
        // Nobody is part way through an artist.
        if !music {
            facets.push(flag(RESUMABLE));
        }
        facets.push(flag(FAVOURITE));
        facets.extend(
            [
                listed(GENRE, !filters2.genres.is_empty()),
                listed(YEARS, !filters.years.is_empty()),
                listed(CONTENT_RATINGS, !filters.official_ratings.is_empty()),
                listed(STATUS, shows),
                // A show's files are its episodes, and an artist's are tracks, so neither
                // has a resolution.
                listed(RESOLUTION, !shows && !music),
                listed(AUDIO_LANGUAGE, !filters2.audio_languages.is_empty()),
                listed(SUBTITLE_LANGUAGE, !filters2.subtitle_languages.is_empty()),
                listed(TAG, !filters.tags.is_empty()),
            ]
            .into_iter()
            .flatten(),
        );
        Ok(facets)
    }

    /// The letters a library can be jumped into. Not asked for: every library has the
    /// same alphabet, and an empty letter is an empty list rather than an error.
    pub async fn letters(&self, _section: &str) -> Result<Vec<Letter>> {
        Ok(std::iter::once(BEFORE_A.to_string())
            .chain(('A'..='Z').map(String::from))
            .map(|letter| Letter {
                key: letter.clone(),
                label: letter,
            })
            .collect())
    }

    /// The values one facet can take, asked for again rather than carried from the facet
    /// menu. A library's tags run to thousands, and most facets are never opened.
    pub async fn values(&self, values: &Listing) -> Result<Vec<Choice>> {
        let (param, section) = values
            .as_str()
            .split_once(':')
            .context("not a list of values this server handed out")?;
        let choice = |value: String, label: String| Choice { value, label };
        Ok(match param {
            "genreIds" | "audioLanguages" | "subtitleLanguages" => {
                let filters: Filters2 = self.facet_values(section, "/Items/Filters2").await?;
                match param {
                    "genreIds" => filters
                        .genres
                        .into_iter()
                        .filter_map(|genre| Some(choice(genre.id?, genre.name?)))
                        .collect(),
                    "audioLanguages" => languages(filters.audio_languages),
                    _ => languages(filters.subtitle_languages),
                }
            }
            "seriesStatus" => vec![
                choice("Continuing".into(), "Continuing".into()),
                choice("Ended".into(), "Ended".into()),
            ],
            "resolution" => RESOLUTIONS
                .iter()
                .map(|&(value, label, _, _)| choice(value.into(), label.into()))
                .collect(),
            _ => {
                let filters: Filters = self.facet_values(section, "/Items/Filters").await?;
                let named = |names: Vec<String>| {
                    names
                        .into_iter()
                        .map(|name| choice(name.clone(), name))
                        .collect()
                };
                match param {
                    // Newest first, as a year is usually wanted.
                    "years" => filters
                        .years
                        .into_iter()
                        .rev()
                        .map(|year| choice(year.to_string(), year.to_string()))
                        .collect(),
                    "officialRatings" => named(filters.official_ratings),
                    _ => named(filters.tags),
                }
            }
        })
    }

    /// A library's list as a refinement now describes it. The title breaks ties, so an
    /// ordering most items share - a year, a rating - still reads in some sense.
    pub async fn refined(&self, refine: &Refine, page: Option<Page>) -> Result<PageItems> {
        let (sort_by, sort_order) = match &refine.sort {
            Some(sort) if sort.key != "SortName" => (
                format!("{},SortName", sort.key),
                if sort.descending_by_default {
                    "Descending,Ascending"
                } else {
                    "Ascending,Ascending"
                },
            ),
            _ => ("SortName".to_string(), "Ascending"),
        };
        let mut request = self.library(&refine.section, page, (&sort_by, sort_order))?;
        if let Some(filter) = &refine.filter {
            let artists = matches!(
                shape(Library::parse(&refine.section).collection),
                Some(Shape::Artists)
            );
            request = request.query(&narrowed(&filter.param, &filter.value, artists));
        }
        if let Some(letter) = &refine.letter {
            request = request.query(&[match letter.key.as_str() {
                BEFORE_A => ("nameLessThan", "A"),
                letter => ("nameStartsWith", letter),
            }]);
        }
        let result: super::wire::QueryResult = Self::read(request, "/Items").await?;
        Ok(result.page())
    }

    /// Either filters route, asked about the types the library lists: a music library's
    /// facets are its artists', which is also what the artists route narrows by.
    async fn facet_values<T: serde::de::DeserializeOwned>(
        &self,
        section: &str,
        route: &str,
    ) -> Result<T> {
        let library = Library::parse(section);
        let types = match shape(library.collection) {
            Some(Shape::Typed(types)) => types,
            Some(Shape::Artists) => "MusicArtist",
            None => "",
        };
        let request = self.get(route).query(&[
            ("userId", self.user_id.as_str()),
            ("parentId", library.id),
            ("includeItemTypes", types),
        ]);
        Self::read(request, route).await
    }
}

fn languages(languages: Vec<super::wire::Language>) -> Vec<Choice> {
    languages
        .into_iter()
        .filter_map(|language| {
            Some(Choice {
                value: language.value?,
                label: language.name?,
            })
        })
        .collect()
}

/// The query a narrowing stands for. A facet with values set its own parameter; the
/// yes-or-no ones and resolution are named by us, and spelled here.
///
/// The artists route has no `isPlayed` and ignores it, answering with every artist, so
/// played state is asked for there through `filters=`.
fn narrowed<'a>(param: &'a str, value: &'a str, artists: bool) -> Vec<(&'a str, &'a str)> {
    match (param, artists) {
        ("unplayed", false) => vec![("isPlayed", "false")],
        ("played", false) => vec![("isPlayed", "true")],
        ("unplayed", true) => vec![("filters", "IsUnplayed")],
        ("played", true) => vec![("filters", "IsPlayed")],
        ("resumable", _) => vec![("filters", "IsResumable")],
        ("favorite", _) => vec![("isFavorite", "true")],
        ("resolution", _) => RESOLUTIONS
            .iter()
            .find(|&&(bucket, ..)| bucket == value)
            .map(|&(_, _, min, max)| {
                let min = min.map(|width| ("minWidth", width));
                let max = max.map(|width| ("maxWidth", width));
                min.into_iter().chain(max).collect()
            })
            .unwrap_or_default(),
        _ => vec![(param, value)],
    }
}
