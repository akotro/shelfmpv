use std::time::Duration;

use anyhow::Result;
use tokio::sync::mpsc;

use crate::event::{Msg, Refine};
use crate::jellyfin;
use crate::media::progress::{Playing, Report};
use crate::media::Page;
use crate::media::{
    Art, Change, Choice, Facet, Follow, Letter, Listing, Marker, PageItems, Playable, Queued,
    Section, ServerId, Session, Shelf, Sort, Wanted,
};
use crate::plex;

macro_rules! each {
    ($server:expr, $backend:ident => $call:expr) => {
        match $server {
            Server::Plex($backend) => $call,
            Server::Jellyfin($backend) => $call,
        }
    };
}

const PHOTO_BYTES: usize = 16 * 1024 * 1024;

pub(crate) async fn read_within(mut response: reqwest::Response, limit: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if bytes.len() + chunk.len() > limit {
            anyhow::bail!("the answer is over {} MiB", limit >> 20);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

#[derive(Debug, Clone)]
pub enum Server {
    Plex(plex::Server),
    Jellyfin(jellyfin::Server),
}

impl From<jellyfin::Server> for Server {
    fn from(server: jellyfin::Server) -> Self {
        Self::Jellyfin(server)
    }
}

impl From<plex::Server> for Server {
    fn from(server: plex::Server) -> Self {
        Self::Plex(server)
    }
}

impl Server {
    pub fn base(&self) -> &str {
        each!(self, server => &server.base)
    }

    pub async fn name(&self) -> Result<Option<String>> {
        each!(self, server => server.name().await)
    }

    pub async fn sections(&self) -> Result<Vec<Section>> {
        each!(self, server => server.sections().await)
    }

    pub async fn section_items(&self, section: &str, page: Page) -> Result<PageItems> {
        each!(self, server => server.section_items(section, page).await)
    }

    pub async fn section_hubs(&self, section: &str) -> Result<Vec<Shelf>> {
        each!(self, server => server.section_hubs(section).await)
    }

    pub async fn listing(&self, listing: &Listing, page: Option<Page>) -> Result<PageItems> {
        each!(self, server => server.listing(listing, page).await)
    }

    pub fn playlists_listing(&self) -> Listing {
        each!(self, server => server.playlists_listing())
    }

    pub fn sessions_listing(&self) -> Listing {
        each!(self, server => server.sessions_listing())
    }

    pub async fn at(&self, path: &str) -> Result<PageItems> {
        each!(self, server => server.at(path).await)
    }

    pub async fn named(&self, key: &str) -> Result<PageItems> {
        match self {
            Self::Plex(plex) => plex.at(key).await,
            Self::Jellyfin(jellyfin) => jellyfin.metadata(key).await,
        }
    }

    pub async fn metadata(&self, id: &str) -> Result<PageItems> {
        each!(self, server => server.metadata(id).await)
    }

    pub async fn metadata_many(&self, ids: &[&str]) -> Result<PageItems> {
        each!(self, server => server.metadata_many(ids).await)
    }

    pub async fn children(&self, id: &str) -> Result<PageItems> {
        each!(self, server => server.children(id).await)
    }

    pub async fn children_described(&self, id: &str) -> Result<PageItems> {
        each!(self, server => server.children_described(id).await)
    }

    pub async fn playlist(&self, id: &str, page: Option<Page>) -> Result<PageItems> {
        each!(self, server => server.playlist(id, page).await)
    }

    pub async fn sessions(&self) -> Result<PageItems> {
        each!(self, server => server.sessions().await)
    }

    pub async fn continue_watching(&self) -> Result<PageItems> {
        each!(self, server => server.continue_watching().await)
    }

    pub async fn promoted(&self, count: i64) -> Result<Vec<Shelf>> {
        each!(self, server => server.promoted(count).await)
    }

    pub async fn search(&self, query: &str) -> Result<Vec<Shelf>> {
        each!(self, server => server.search(query).await)
    }

    pub async fn raw(&self, path: &str) -> Result<serde_json::Value> {
        each!(self, server => server.raw(path).await)
    }

    pub fn file_url(&self, path: &str) -> Result<String> {
        match self {
            Self::Plex(plex) => plex.url(path),
            Self::Jellyfin(jellyfin) => Ok(jellyfin.file_url(path)),
        }
    }

    pub async fn photo(&self, art: &Art, width: u32, height: u32) -> Result<Vec<u8>> {
        let photo = each!(self, server => server.photo(art, width, height).await)?;
        read_within(photo, PHOTO_BYTES).await
    }

    pub async fn sorts(&self, section: &str) -> Result<Vec<Sort>> {
        each!(self, server => server.sorts(section).await)
    }

    pub async fn filters(&self, section: &str) -> Result<Vec<Facet>> {
        each!(self, server => server.filters(section).await)
    }

    pub async fn letters(&self, section: &str) -> Result<Vec<Letter>> {
        each!(self, server => server.letters(section).await)
    }

    pub async fn values(&self, values: &Listing) -> Result<Vec<Choice>> {
        each!(self, server => server.values(values).await)
    }

    pub async fn refined(&self, refine: &Refine, page: Option<Page>) -> Result<PageItems> {
        each!(self, server => server.refined(refine, page).await)
    }

    pub async fn queue(&self, follow: &Follow, id: &str) -> Result<Queued> {
        each!(self, server => server.queue(follow, id).await)
    }

    pub async fn resolve(&self, wanted: &Wanted<'_>) -> Result<Playable> {
        each!(self, server => server.resolve(wanted).await)
    }

    pub async fn follower(&self, wanted: &Wanted<'_>) -> Result<Playable> {
        each!(self, server => server.follower(wanted).await)
    }

    pub async fn stop(&self, session: &Session) -> Result<()> {
        each!(self, server => server.stop(session).await)
    }

    /// End the conversion a change of tracks leaves behind: Jellyfin ends one on the stopped report, and none is sent for this, so it is ended by name, as jellyfin-web does.
    pub async fn abandon(&self, session: &Session) -> Result<()> {
        match self {
            Self::Plex(plex) => plex.stop(session).await,
            Self::Jellyfin(jellyfin) => jellyfin.abandon(session).await,
        }
    }

    pub async fn select_streams(&self, change: &Change) -> Result<()> {
        match self {
            Self::Plex(plex) => plex.select_streams(change).await,
            // Jellyfin learns the choice from the progress reports, which name the tracks.
            Self::Jellyfin(_) => Ok(()),
        }
    }

    pub async fn markers(&self, id: &str) -> Result<Vec<Marker>> {
        match self {
            Self::Plex(plex) => Ok(plex
                .metadata(id)
                .await?
                .items
                .into_iter()
                .next()
                .map(|item| item.markers)
                .unwrap_or_default()),
            Self::Jellyfin(jellyfin) => jellyfin.markers(id).await,
        }
    }

    pub fn heartbeat(&self) -> Duration {
        match self {
            Self::Plex(_) => Duration::from_secs(10),
            Self::Jellyfin(_) => Duration::from_secs(5),
        }
    }

    pub fn relays_casting(&self) -> bool {
        match self {
            Self::Plex(_) => false,
            Self::Jellyfin(jellyfin) => jellyfin.casting,
        }
    }

    pub async fn listen(self, id: ServerId, tx: mpsc::Sender<Msg>) {
        match self {
            Self::Plex(plex) => plex::events::listen(plex, id, tx).await,
            Self::Jellyfin(jellyfin) => jellyfin::events::listen(jellyfin, id, tx).await,
        }
    }

    pub async fn report(&self, item: &Playing, report: Report) -> Result<()> {
        each!(self, server => server.report(item, report).await)
    }

    /// Plex's own watch rule does not count a play stopped just short of the end, so it must be said; Jellyfin's stopped report is enough.
    pub async fn finished(&self, id: &str) -> Result<()> {
        match self {
            Self::Plex(plex) => plex.mark(id, true).await,
            Self::Jellyfin(_) => Ok(()),
        }
    }

    pub async fn mark(&self, id: &str, watched: bool) -> Result<()> {
        each!(self, server => server.mark(id, watched).await)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn an_answer_is_read_up_to_its_limit_and_no_further() {
        use wiremock::{matchers::any, Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(any())
            .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![7; 1_000]))
            .mount(&server)
            .await;
        let answer = || async { reqwest::get(server.uri()).await.expect("answered") };
        assert_eq!(
            read_within(answer().await, 1_000).await.unwrap().len(),
            1_000
        );
        assert!(read_within(answer().await, 999).await.is_err());
    }
}
