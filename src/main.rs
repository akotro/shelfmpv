use anyhow::{Context, Result};
use clap::{Parser, Subcommand};

use plexmpv::config::Config;
use plexmpv::connect;
use plexmpv::plex::models::{MediaContainer, Metadata};
use plexmpv::plex::{auth, Http, Page, Server};
use plexmpv::ui;

#[derive(Parser)]
#[command(name = "plexmpv", version, about = "Browse Plex and play in mpv")]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Sign in to plex.tv via the PIN flow.
    Login,
    /// Discard the stored token and server selection.
    Logout,
    /// List servers reachable by this account.
    Servers,
    /// Choose which server to use, by name or machine identifier.
    UseServer { server: String },
    /// List library sections.
    Sections,
    /// List items in a library section.
    Browse {
        section: String,
        #[arg(long, default_value_t = 0)]
        start: i64,
        #[arg(long, default_value_t = 50)]
        size: i64,
    },
    /// Show one item, including its media parts.
    Item { rating_key: String },
    /// List the children of an item (seasons of a show, episodes of a season).
    Children { rating_key: String },
    /// Continue Watching hub.
    Continue,
    /// On Deck.
    OnDeck,
    /// Recently added.
    Recent {
        #[arg(long, default_value_t = 25)]
        size: i64,
    },
    /// Search the library.
    Search { query: String },
    /// GET an arbitrary server path and pretty-print the JSON.
    Raw { path: String },
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("PLEXMPV_LOG")
                .unwrap_or_else(|_| "warn".into()),
        )
        .with_writer(std::io::stderr)
        .init();

    let cli = Cli::parse();
    match cli.command {
        Some(Command::Login) => login().await,
        Some(Command::Logout) => logout(),
        Some(Command::Servers) => servers().await,
        Some(Command::UseServer { server }) => use_server(&server).await,
        Some(Command::Sections) => {
            let server = connect().await?;
            print_container(&server.sections().await?);
            Ok(())
        }
        Some(Command::Browse {
            section,
            start,
            size,
        }) => {
            let server = connect().await?;
            let page = Page { start, size };
            let container = server.section_items(&section, page).await?;
            println!(
                "{}..{} of {}",
                start,
                start + container.metadata.len() as i64,
                container.total()
            );
            print_container(&container);
            Ok(())
        }
        Some(Command::Item { rating_key }) => {
            let server = connect().await?;
            let container = server.metadata(&rating_key).await?;
            for item in &container.metadata {
                print_item_detail(&server, item);
            }
            Ok(())
        }
        Some(Command::Children { rating_key }) => {
            let server = connect().await?;
            print_container(&server.children(&rating_key).await?);
            Ok(())
        }
        Some(Command::Continue) => {
            let server = connect().await?;
            print_container(&server.continue_watching().await?);
            Ok(())
        }
        Some(Command::OnDeck) => {
            let server = connect().await?;
            print_container(&server.on_deck().await?);
            Ok(())
        }
        Some(Command::Recent { size }) => {
            let server = connect().await?;
            let page = Page { start: 0, size };
            print_container(&server.recently_added(page).await?);
            Ok(())
        }
        Some(Command::Search { query }) => {
            let server = connect().await?;
            let container = server.search(&query).await?;
            for hub in &container.hub {
                if hub.metadata.is_empty() && hub.directory.is_empty() {
                    continue;
                }
                println!("\n# {}", hub.title.as_deref().unwrap_or("results"));
                for item in &hub.metadata {
                    print_metadata_line(item);
                }
                for dir in &hub.directory {
                    println!("  {}", dir.title.as_deref().unwrap_or("?"));
                }
            }
            Ok(())
        }
        Some(Command::Raw { path }) => {
            let server = connect().await?;
            println!(
                "{}",
                serde_json::to_string_pretty(&server.raw(&path).await?)?
            );
            Ok(())
        }
        None => ui::run(connect().await?).await,
    }
}

async fn login() -> Result<()> {
    let mut cfg = Config::load()?;
    let http = Http::new(&cfg.client_id)?;

    if let Some(token) = cfg.token.clone() {
        if auth::validate(&http, &token).await? {
            println!("Already signed in.");
            return pick_server(&http, &mut cfg).await;
        }
        println!("Stored token was rejected, signing in again.");
    }

    let pin = auth::create_pin(&http).await?;
    let url = auth::auth_url(&cfg.client_id, &pin.code);

    println!("Open this URL and approve access:\n\n  {url}\n");
    open_browser(&url);
    println!("Waiting for approval...");

    let token = auth::poll_pin(&http, &pin).await?;
    cfg.token = Some(token);
    cfg.save()?;

    println!("Signed in. Token stored at {}", Config::path()?.display());
    pick_server(&http, &mut cfg).await
}

/// Auto-select the server when there is exactly one, otherwise list the choices.
async fn pick_server(http: &Http, cfg: &mut Config) -> Result<()> {
    let resources = http.resources(cfg.token()?).await?;
    match resources.as_slice() {
        [] => println!("No servers found on this account."),
        [only] => {
            cfg.select_server(&only.client_identifier);
            cfg.save()?;
            println!("Using server '{}'.", only.name);
        }
        many => {
            println!("\nServers available - pick one with `plexmpv use-server <name>`:");
            for resource in many {
                println!("  {}", resource.name);
            }
        }
    }
    Ok(())
}

fn logout() -> Result<()> {
    let mut cfg = Config::load()?;
    cfg.token = None;
    cfg.server_id = None;
    cfg.clear_connection();
    cfg.save()?;
    println!("Signed out. Client identifier kept so progress stays attributed.");
    Ok(())
}

async fn servers() -> Result<()> {
    let cfg = Config::load()?;
    let http = Http::new(&cfg.client_id)?;
    let resources = http.resources(cfg.token()?).await?;

    for resource in &resources {
        let selected = cfg.server_id.as_deref() == Some(resource.client_identifier.as_str());
        println!(
            "{} {} ({}, {})",
            if selected { "*" } else { " " },
            resource.name,
            if resource.owned { "owned" } else { "shared" },
            resource.client_identifier
        );
        for connection in &resource.connections {
            println!(
                "      {} {}{}",
                connection.uri,
                if connection.local { "local" } else { "remote" },
                if connection.relay { " relay" } else { "" }
            );
        }
    }
    Ok(())
}

async fn use_server(needle: &str) -> Result<()> {
    let mut cfg = Config::load()?;
    let http = Http::new(&cfg.client_id)?;
    let resources = http.resources(cfg.token()?).await?;

    let found = resources
        .iter()
        .find(|r| r.name.eq_ignore_ascii_case(needle) || r.client_identifier == needle)
        .with_context(|| format!("no server matching '{needle}'"))?;

    cfg.select_server(&found.client_identifier);
    cfg.save()?;
    println!("Using server '{}'.", found.name);
    Ok(())
}

async fn connect() -> Result<Server> {
    let mut cfg = Config::load()?;
    let http = Http::new(&cfg.client_id)?;

    match connect::reach(&http, &cfg).await? {
        connect::Reached::Cache(server) => {
            refresh_in_background(http, cfg);
            Ok(server)
        }
        connect::Reached::Discovery { server, token } => {
            cfg.cache_connection(&server.base, &token);
            cfg.save()?;
            Ok(server)
        }
    }
}

/// A remembered address that still answers is not necessarily the one the server wants
/// used, and it may move while nothing is looking. Re-check off the critical path so the
/// cache heals before anyone waits on it failing.
fn refresh_in_background(http: Http, cfg: Config) {
    tokio::spawn(async move {
        let refreshed = connect::discover(&http, &cfg)
            .await
            .and_then(|(server, token)| connect::remember(&cfg, &server.base, &token));

        if let Err(e) = refreshed {
            tracing::debug!(error = format!("{e:#}"), "background rediscovery failed");
        }
    });
}

fn open_browser(url: &str) {
    let opener = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let _ = std::process::Command::new(opener)
        .arg(url)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

fn print_container(container: &MediaContainer) {
    for dir in &container.directory {
        println!(
            "  {:<8} {:<10} {}",
            dir.key.as_deref().unwrap_or("-"),
            dir.kind.as_deref().unwrap_or("-"),
            dir.title.as_deref().unwrap_or("?")
        );
    }
    for item in &container.metadata {
        print_metadata_line(item);
    }
}

fn print_metadata_line(item: &Metadata) {
    let marker = match (item.is_watched(), item.progress()) {
        (_, Some(p)) if p > 0.0 => format!("{:>3.0}%", p * 100.0),
        (true, _) => "  ok".to_string(),
        _ => "   *".to_string(),
    };
    println!(
        "  {:<8} {} {:<9} {}",
        item.rating_key.as_deref().unwrap_or("-"),
        marker,
        item.kind.as_deref().unwrap_or("-"),
        item.display_title()
    );
}

fn print_item_detail(server: &Server, item: &Metadata) {
    println!("{}", item.display_title());
    println!("  ratingKey: {}", item.rating_key.as_deref().unwrap_or("-"));
    println!("  key:       {}", item.key.as_deref().unwrap_or("-"));
    println!("  duration:  {}", format_ms(item.duration));
    println!("  offset:    {}", format_ms(item.view_offset));

    if let Some(media) = item.best_media() {
        println!(
            "  media:     {}x{} {} / {}",
            media.width.unwrap_or(0),
            media.height.unwrap_or(0),
            media.video_codec.as_deref().unwrap_or("?"),
            media.audio_codec.as_deref().unwrap_or("?")
        );
    }
    if let Some(part) = item.best_part() {
        println!("  file:      {}", part.file.as_deref().unwrap_or("-"));
        match part.key.as_deref() {
            Some(key) => {
                // Redact the token so this output stays safe to paste.
                let full = server.part_url(key);
                let without_token = full.split('?').next().unwrap_or(&full);
                println!("  play url:  {without_token}?X-Plex-Token=***");
            }
            None => println!("  play url:  <no part key>"),
        }
        for stream in &part.stream {
            let kind = match stream.stream_type {
                Some(1) => "video",
                Some(2) => "audio",
                Some(3) => "sub",
                _ => "?",
            };
            println!(
                "    [{}] {:<5} {} {}",
                stream.id.as_deref().unwrap_or("-"),
                kind,
                stream.display_title.as_deref().unwrap_or("-"),
                if stream.selected.unwrap_or(false) {
                    "(selected)"
                } else {
                    ""
                }
            );
        }
    }
}

fn format_ms(ms: Option<i64>) -> String {
    match ms {
        Some(ms) if ms > 0 => {
            let total = ms / 1000;
            format!(
                "{:02}:{:02}:{:02}",
                total / 3600,
                (total / 60) % 60,
                total % 60
            )
        }
        _ => "-".to_string(),
    }
}
