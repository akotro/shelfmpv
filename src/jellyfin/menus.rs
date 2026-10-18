use anyhow::{Context, Result};

use super::client::{shape, Library, Server, Shape};
use super::wire::{Filters, Filters2};
use crate::event::Refine;
use crate::media::{Choice, Facet, Letter, Listing, Page, PageItems, Sort};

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

// `DatePlayed` on a series answers in no useful order; `SeriesDatePlayed` reads its
// episodes.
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

// An artist is never played, whatever was heard; ordering by plays would order by name.
const ARTISTS: &[Ordering] = &[TITLE, ADDED, RANDOM];

const UNPLAYED: (&str, &str) = ("unplayed", "Unplayed");
const PLAYED: (&str, &str) = ("played", "Played");
const RESUMABLE: (&str, &str) = ("resumable", "In Progress");
const FAVOURITE: (&str, &str) = ("favorite", "Favourites");

const GENRE: (&str, &str) = ("genreIds", "Genre");
const YEARS: (&str, &str) = ("years", "Year");
const CONTENT_RATINGS: (&str, &str) = ("officialRatings", "Content Rating");
const TAG: (&str, &str) = ("tags", "Tag");
const AUDIO_LANGUAGE: (&str, &str) = ("audioLanguages", "Audio Language");
const SUBTITLE_LANGUAGE: (&str, &str) = ("subtitleLanguages", "Subtitle Language");
const STATUS: (&str, &str) = ("seriesStatus", "Status");
// Ours: widths rather than `isHd`/`is4K`, which answer with nothing on Jellyfin 12.1.
const RESOLUTION: (&str, &str) = ("resolution", "Resolution");

const RESOLUTIONS: [(&str, &str, Option<&str>, Option<&str>); 3] = [
    ("4k", "4K", Some("3800"), None),
    ("hd", "HD", Some("1200"), Some("3799")),
    ("sd", "SD", None, Some("1199")),
];

const BEFORE_A: &str = "#";

impl Server {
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
        let mut facets = if music {
            Vec::new()
        } else {
            vec![flag(UNPLAYED), flag(PLAYED), flag(RESUMABLE)]
        };
        facets.push(flag(FAVOURITE));
        facets.extend(
            [
                listed(GENRE, !filters2.genres.is_empty()),
                listed(YEARS, !filters.years.is_empty()),
                listed(CONTENT_RATINGS, !filters.official_ratings.is_empty()),
                listed(STATUS, shows),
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

    pub async fn letters(&self, _section: &str) -> Result<Vec<Letter>> {
        Ok(std::iter::once(BEFORE_A.to_string())
            .chain(('A'..='Z').map(String::from))
            .map(|letter| Letter {
                key: letter.clone(),
                label: letter,
            })
            .collect())
    }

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
            request = request.query(&narrowed(&filter.param, &filter.value));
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

fn narrowed<'a>(param: &'a str, value: &'a str) -> Vec<(&'a str, &'a str)> {
    match param {
        "unplayed" => vec![("isPlayed", "false")],
        "played" => vec![("isPlayed", "true")],
        "resumable" => vec![("filters", "IsResumable")],
        "favorite" => vec![("isFavorite", "true")],
        "resolution" => RESOLUTIONS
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
