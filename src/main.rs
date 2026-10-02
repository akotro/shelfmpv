use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};

use shelfmpv::cast;
use shelfmpv::config::{Chosen, Config, JellyfinServer};
use shelfmpv::connect;
use shelfmpv::jellyfin;
use shelfmpv::logging;
use shelfmpv::media::{Item, PageItems, Section, Track};
use shelfmpv::plex::{self, auth, Http, Page};
use shelfmpv::quality;
use shelfmpv::serve;
use shelfmpv::server::Server;
use shelfmpv::settings;
use shelfmpv::ui;

#[derive(Parser)]
#[command(
    name = "shelfmpv",
    version,
    about = "Browse Plex or Jellyfin and play in mpv"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
    #[command(flatten)]
    cast: CastArgs,
    #[command(flatten)]
    settings: SettingsArgs,
}

/// Everything settable that is not about casting. Optional throughout, so saying
/// nothing here leaves the environment and the config file to decide.
/// Marked global throughout: `shelfmpv serve --cast-port 32500` is the way anyone would
/// reach for these, and clap otherwise only accepts them before the subcommand.
#[derive(clap::Args, Clone)]
struct SettingsArgs {
    /// Use a different config file [env: PLEXMPV_CONFIG]
    #[arg(long, value_name = "PATH", global = true)]
    config: Option<std::path::PathBuf>,
    /// Player to run instead of mpv
    #[arg(long, value_name = "PATH", global = true)]
    mpv: Option<String>,
    /// Extra argument to hand to mpv; repeat for more than one
    // mpv arguments start with a hyphen, which clap would otherwise read as the next
    // flag rather than as this one's value.
    #[arg(
        long = "mpv-arg",
        value_name = "ARG",
        allow_hyphen_values = true,
        global = true
    )]
    mpv_args: Vec<String>,
    /// Shelf to leave off the home screen; repeat for more than one
    #[arg(long = "hide-shelf", value_name = "SHELF", global = true)]
    hide_shelves: Vec<String>,
    /// Draw artwork, asking the terminal what it can manage
    #[arg(long, overrides_with = "no_posters", global = true)]
    posters: bool,
    /// Draw no artwork, and do not query the terminal
    #[arg(long, overrides_with = "posters", global = true)]
    no_posters: bool,
    /// Report the mouse: wheel scrolls, clicking selects
    #[arg(long, overrides_with = "no_mouse", global = true)]
    mouse: bool,
    /// Leave the mouse to the terminal, so dragging selects text as usual
    #[arg(long, overrides_with = "mouse", global = true)]
    no_mouse: bool,
    /// Say on mpv's OSD when seeking forward would skip an intro
    #[arg(long, overrides_with = "no_skip_intro", global = true)]
    skip_intro: bool,
    /// Say nothing about intros
    #[arg(long, overrides_with = "skip_intro", global = true)]
    no_skip_intro: bool,
    /// Skip intros without being asked
    #[arg(long, overrides_with = "no_skip_intro_always", global = true)]
    skip_intro_always: bool,
    /// Wait to be asked before skipping an intro
    #[arg(long, overrides_with = "skip_intro_always", global = true)]
    no_skip_intro_always: bool,
    /// Say on mpv's OSD when seeking forward would skip the credits
    #[arg(long, overrides_with = "no_skip_credits", global = true)]
    skip_credits: bool,
    /// Say nothing about credits
    #[arg(long, overrides_with = "skip_credits", global = true)]
    no_skip_credits: bool,
    /// How much of a file to ask for: original, or a ceiling such as "4 Mbps"
    #[arg(long, value_name = "QUALITY", global = true)]
    quality: Option<quality::Quality>,
    /// Tracing filter, e.g. shelfmpv=debug
    #[arg(long, value_name = "FILTER", global = true)]
    log: Option<String>,
    /// Where the browsing session writes its logs: a path, "-" for stderr, or "off"
    #[arg(long, value_name = "PATH", global = true)]
    log_file: Option<String>,
}

impl From<SettingsArgs> for settings::Options {
    fn from(args: SettingsArgs) -> Self {
        Self {
            mpv: args.mpv,
            // An empty list is nobody asking, not somebody asking for no arguments.
            mpv_args: (!args.mpv_args.is_empty()).then_some(args.mpv_args),
            posters: match (args.posters, args.no_posters) {
                (true, false) => Some(true),
                (false, true) => Some(false),
                _ => None,
            },
            skip_intro: either(args.skip_intro, args.no_skip_intro),
            skip_intro_always: either(args.skip_intro_always, args.no_skip_intro_always),
            skip_credits: either(args.skip_credits, args.no_skip_credits),
            hide_shelves: (!args.hide_shelves.is_empty()).then_some(args.hide_shelves),
            quality: args.quality,
            mouse: either(args.mouse, args.no_mouse),
            log: args.log,
            log_file: args.log_file,
        }
    }
}

/// A pair of opposed flags, where saying neither is no opinion at all.
fn either(yes: bool, no: bool) -> Option<bool> {
    match (yes, no) {
        (true, false) => Some(true),
        (false, true) => Some(false),
        _ => None,
    }
}

/// Casting, as asked for on the command line. Everything is optional so that saying
/// nothing here leaves the environment and the config file to decide.
#[derive(clap::Args)]
struct CastArgs {
    /// Do not offer this player as a cast target.
    #[arg(long, global = true)]
    no_cast: bool,
    /// Name to show in cast menus [default: this machine's hostname]
    #[arg(long, value_name = "NAME", global = true)]
    cast_name: Option<String>,
    /// Address to accept cast commands on [default: 0.0.0.0]
    #[arg(long, value_name = "ADDR", global = true)]
    cast_bind: Option<std::net::IpAddr>,
    /// Port to accept cast commands on, or 0 for any free port [default: 32500]
    #[arg(long, value_name = "PORT", global = true)]
    cast_port: Option<u16>,
    /// Address of the interface to be discovered on [default: whichever the routes pick]
    #[arg(long, value_name = "ADDR", global = true)]
    cast_interface: Option<std::net::Ipv4Addr>,
}

impl From<CastArgs> for cast::Options {
    fn from(args: CastArgs) -> Self {
        Self {
            // Only ever a refusal: there is nothing to turn casting on over, since it
            // is on unless something turns it off.
            enabled: args.no_cast.then_some(false),
            name: args.cast_name,
            bind: args.cast_bind,
            port: args.cast_port,
            interface: args.cast_interface,
        }
    }
}

#[derive(Subcommand)]
enum LoginTo {
    /// Sign in to plex.tv via the PIN flow.
    Plex,
    /// Sign in to a Jellyfin server: with QuickConnect where the server allows it, else
    /// with a name and password.
    Jellyfin {
        /// Where the server is, as you would type it into a browser. Looked for on the
        /// local network if left out.
        url: Option<String>,
        /// Sign in as this user with a password rather than QuickConnect. The password
        /// is asked for unless given.
        #[arg(long)]
        user: Option<String>,
        /// The password for `--user`. Visible to anyone who can list processes, so best
        /// left out and typed when asked.
        #[arg(long, requires = "user")]
        password: Option<String>,
        /// Sign in with an API key made in the server's dashboard. Needs `--user` to say
        /// whose library to show, since a key belongs to nobody.
        #[arg(long, requires = "user", conflicts_with = "password")]
        api_key: Option<String>,
    },
}

#[derive(Subcommand)]
enum Command {
    /// Sign in: to plex.tv, to a Jellyfin server, or - with neither named - again to
    /// whichever is in use.
    Login {
        #[command(subcommand)]
        to: Option<LoginTo>,
    },
    /// Forget the sign-in for the server in use: the plex.tv account, or the one Jellyfin
    /// server.
    Logout,
    /// List every server known: the plex.tv account's, and the Jellyfin ones signed in to.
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
    /// Recently added.
    Recent {
        #[arg(long, default_value_t = 25)]
        size: i64,
    },
    /// Search the library.
    Search { query: String },
    /// GET an arbitrary server path and pretty-print the JSON.
    Raw { path: String },
    /// Show every setting as it stands, and which layer decided it.
    Config,
    /// Run as a cast target only, with no terminal UI, until interrupted.
    Serve,
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();

    // Before the config is read, because it decides which config is read. The env var
    // is already the override everything else goes through, so the flag feeds it.
    if let Some(path) = &cli.settings.config {
        std::env::set_var("PLEXMPV_CONFIG", path);
    }

    // Headless has no screen to keep clear and nothing else to show for itself, so it
    // says what it is doing unless asked for something else. This sits underneath the
    // config file, so any of the three layers still overrides it.
    let floor = match cli.command {
        Some(Command::Serve) => settings::Options {
            log: Some("shelfmpv=info".into()),
            ..Default::default()
        },
        _ => settings::Options::default(),
    };
    let settings = settle(cli.settings.clone(), floor)?;
    // The browsing session owns the screen, so its logs go to a file and to the pane
    // rather than over the top of the frame. Everything else is printing to the
    // terminal anyway and keeps writing to stderr.
    let records = match cli.command {
        None => Some(logging::in_app(
            &settings.log,
            logging::sink(&settings.log_file),
        )?),
        _ => {
            logging::to_stderr(&settings.log)?;
            // Accepted everywhere because it is a global flag, and it does nothing here:
            // stderr is where a service wants its logs, since that is what journald and
            // anything like it reads. Said rather than ignored, so a `--log-file` in a
            // unit file is not quietly doing nothing.
            if cli.settings.log_file.is_some() {
                tracing::warn!(
                    "--log-file applies to the browsing session; this command logs to stderr"
                );
            }
            None
        }
    };

    match cli.command {
        Some(Command::Login { to: None }) => login_again().await,
        Some(Command::Login {
            to: Some(LoginTo::Plex),
        }) => login().await,
        Some(Command::Login {
            to:
                Some(LoginTo::Jellyfin {
                    url,
                    user,
                    password,
                    api_key,
                }),
        }) => login_jellyfin(url, user, password, api_key).await,
        Some(Command::Logout) => logout(),
        Some(Command::Config) => show_config(cli.settings, cli.cast),
        Some(Command::Servers) => servers().await,
        Some(Command::UseServer { server }) => use_server(&server).await,
        Some(Command::Sections) => {
            let server = connect().await?;
            print_sections(&server.sections().await?);
            Ok(())
        }
        Some(Command::Browse {
            section,
            start,
            size,
        }) => {
            let server = connect().await?;
            let page = Page { start, size };
            let page = server.section_items(&section, page).await?;
            println!(
                "{}..{} of {}",
                start,
                start + page.items.len() as i64,
                page.total()
            );
            print_items(&page);
            Ok(())
        }
        Some(Command::Item { rating_key }) => {
            let server = connect().await?;
            let container = server.metadata(&rating_key).await?;
            for item in &container.items {
                print_item_detail(&server, item);
            }
            Ok(())
        }
        Some(Command::Children { rating_key }) => {
            let server = connect().await?;
            print_items(&server.children(&rating_key).await?);
            Ok(())
        }
        Some(Command::Continue) => {
            let server = connect().await?;
            print_items(&server.continue_watching().await?);
            Ok(())
        }
        Some(Command::Recent { size }) => {
            let server = connect().await?;
            let page = Page { start: 0, size };
            print_items(&server.recently_added(page).await?);
            Ok(())
        }
        Some(Command::Search { query }) => {
            let server = connect().await?;
            for shelf in server.search(&query).await? {
                if shelf.items.is_empty() {
                    continue;
                }
                println!("\n# {}", shelf.title.as_deref().unwrap_or("results"));
                for item in &shelf.items {
                    print_metadata_line(item);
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
        Some(Command::Serve) => {
            let (server, castable) = castable(connect().await?, cli.cast.into())?;
            serve::run(server, castable, settings).await
        }
        None => {
            let (server, castable) = castable(connect().await?, cli.cast.into())?;
            ui::run(
                server,
                castable,
                settings,
                records.expect("the browsing session records its logs"),
            )
            .await
        }
    }
}

async fn login() -> Result<()> {
    let mut cfg = Config::load()?;
    let http = Http::new(&cfg.client_id)?;

    if let Some(token) = cfg.plex.token.clone() {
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
    cfg.plex.token = Some(token);
    cfg.save()?;

    println!("Signed in. Token stored at {}", Config::path()?.display());
    pick_server(&http, &mut cfg).await
}

/// Auto-select the server when there is exactly one, otherwise list the choices.
async fn pick_server(http: &Http, cfg: &mut Config) -> Result<()> {
    let resources = http.resources(cfg.plex.token()?).await?;
    match resources.as_slice() {
        [] => println!("No servers found on this account."),
        [only] => {
            cfg.choose_plex(&only.client_identifier);
            cfg.save()?;
            println!("Using server '{}'.", only.name);
        }
        many => {
            println!("\nServers available - pick one with `shelfmpv use-server <name>`:");
            for resource in many {
                println!("  {}", resource.name);
            }
        }
    }
    Ok(())
}

/// Sign in again to whichever server is in use, which is Plex unless a Jellyfin one is.
async fn login_again() -> Result<()> {
    let cfg = Config::load()?;
    match cfg.chosen_jellyfin() {
        Some(known) => login_jellyfin(Some(known.base.clone()), None, None, None).await,
        None => login().await,
    }
}

async fn login_jellyfin(
    url: Option<String>,
    user: Option<String>,
    password: Option<String>,
    api_key: Option<String>,
) -> Result<()> {
    let mut cfg = Config::load()?;
    let http = jellyfin::Http::new(&cfg.client_id)?;

    let base = match url {
        Some(url) => jellyfin::base(&url),
        None => {
            println!("Looking for Jellyfin servers on the local network...");
            match jellyfin::lan::discover().await?.as_slice() {
                [] => bail!(
                    "no Jellyfin server answered on the local network - \
                     give its address: `shelfmpv login jellyfin <url>`"
                ),
                [only] => {
                    println!("Found '{}' at {}.", only.name, only.address);
                    jellyfin::base(&only.address)
                }
                many => {
                    println!("\nSeveral answered - sign in to one by its address:");
                    for server in many {
                        println!(
                            "  shelfmpv login jellyfin {}   # {}",
                            server.address, server.name
                        );
                    }
                    return Ok(());
                }
            }
        }
    };
    let info = http.info(&base).await?;
    let name = info.server_name.clone().unwrap_or_else(|| base.clone());

    // Only when nothing was asked of us: asking with a name or a key means signing in
    // with them, whatever is already stored.
    let asked = user.is_some() || api_key.is_some();
    if let Some(known) = cfg
        .jellyfin
        .iter()
        .find(|known| known.id == info.id)
        .cloned()
    {
        if !asked && jellyfin::auth::validate(&http, &base, &known.token).await? {
            println!("Already signed in to '{name}'.");
            cfg.choose_jellyfin(jellyfin_server(
                &info,
                &name,
                &base,
                known.user_id,
                known.token,
            ));
            cfg.save()?;
            return Ok(());
        }
    }

    let account = match (user, password, api_key) {
        (Some(user), _, Some(key)) => jellyfin::auth::by_key(&http, &base, &key, &user).await?,
        (Some(user), password, None) => {
            let password = match password {
                Some(password) => password,
                None => prompt("Password", true)?,
            };
            jellyfin::auth::by_name(&http, &base, &user, &password).await?
        }
        (None, _, _) if jellyfin::auth::quick_connect_enabled(&http, &base).await? => {
            let pending = jellyfin::auth::initiate(&http, &base).await?;
            println!(
                "In a Jellyfin app already signed in to '{name}', open QuickConnect \
                 and enter:\n\n  {}\n",
                pending.code
            );
            println!("Waiting for approval...");
            jellyfin::auth::wait(&http, &base, &pending).await?
        }
        (None, _, _) => {
            println!("'{name}' has QuickConnect turned off, so it takes a name and password.");
            let user = prompt("User", false)?;
            let password = prompt("Password", true)?;
            jellyfin::auth::by_name(&http, &base, &user, &password).await?
        }
    };

    let who = account.user_name.clone().unwrap_or_else(|| "you".into());
    cfg.choose_jellyfin(jellyfin_server(
        &info,
        &name,
        &base,
        account.user_id,
        account.token,
    ));
    cfg.save()?;
    println!(
        "Signed in to '{name}' as {who}. Stored at {}",
        Config::path()?.display()
    );
    Ok(())
}

fn jellyfin_server(
    info: &jellyfin::PublicInfo,
    name: &str,
    base: &str,
    user_id: String,
    token: String,
) -> JellyfinServer {
    JellyfinServer {
        id: info.id.clone(),
        name: name.to_string(),
        base: base.to_string(),
        user_id,
        token,
    }
}

/// Ask for one line on the terminal. A hidden answer is read with echo off, so a password
/// does not sit on screen; where there is no terminal to turn it off on, it is read anyway.
fn prompt(label: &str, hidden: bool) -> Result<String> {
    use std::io::Write;

    let stty = |arg: &str| {
        std::process::Command::new("stty")
            .arg(arg)
            .stdin(std::process::Stdio::inherit())
            .status()
            .is_ok_and(|status| status.success())
    };
    print!("{label}: ");
    std::io::stdout().flush()?;
    let silenced = hidden && stty("-echo");
    let mut line = String::new();
    let read = std::io::stdin().read_line(&mut line);
    if silenced {
        stty("echo");
        println!();
    }
    read.context("reading from the terminal")?;
    Ok(line.trim_end_matches(['\r', '\n']).to_string())
}

fn logout() -> Result<()> {
    let mut cfg = Config::load()?;
    match cfg.chosen_jellyfin().cloned() {
        Some(known) => {
            cfg.sign_out_of_jellyfin(&known.id);
            cfg.save()?;
            println!("Signed out of '{}'.", known.name);
        }
        None => {
            cfg.sign_out_of_plex();
            cfg.save()?;
            println!("Signed out. Client identifier kept so progress stays attributed.");
        }
    }
    Ok(())
}

async fn servers() -> Result<()> {
    let cfg = Config::load()?;

    // Known without asking anybody, so listed first and even when plex.tv is not signed
    // in to.
    for known in &cfg.jellyfin {
        let selected = cfg.server == Some(Chosen::Jellyfin(known.id.clone()));
        println!(
            "{} {} (jellyfin, {})",
            if selected { "*" } else { " " },
            known.name,
            known.id
        );
        println!("      {}", known.base);
    }
    if cfg.plex.token.is_none() && !cfg.jellyfin.is_empty() {
        return Ok(());
    }

    let http = Http::new(&cfg.client_id)?;
    let resources = http.resources(cfg.plex.token()?).await?;
    let plex_in_use = !matches!(cfg.server, Some(Chosen::Jellyfin(_)));

    for resource in &resources {
        let selected = plex_in_use
            && cfg.plex.server_id.as_deref() == Some(resource.client_identifier.as_str());
        println!(
            "{} {} (plex, {}, {})",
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
    let jellyfin = cfg
        .jellyfin
        .iter()
        .find(|known| known.name.eq_ignore_ascii_case(needle) || known.id == needle)
        .cloned();
    if let Some(known) = jellyfin {
        println!("Using server '{}'.", known.name);
        cfg.choose_jellyfin(known);
        cfg.save()?;
        return Ok(());
    }
    if cfg.plex.token.is_none() {
        bail!("no server matching '{needle}'");
    }

    let http = Http::new(&cfg.client_id)?;
    let resources = http.resources(cfg.plex.token()?).await?;

    let found = resources
        .iter()
        .find(|r| r.name.eq_ignore_ascii_case(needle) || r.client_identifier == needle)
        .with_context(|| format!("no server matching '{needle}'"))?;

    cfg.choose_plex(&found.client_identifier);
    cfg.save()?;
    println!("Using server '{}'.", found.name);
    Ok(())
}

/// Everything settable that is not about casting, with the command line beating the
/// environment, and the environment beating the config file.
/// What the settings actually are, and what put them there.
///
/// Defaults live in code so that they can be improved without everyone who ever ran an
/// older version being stuck with the old value, which leaves no file to read them off.
/// This stands in for that file. Naming the layer matters as much as the value: an
/// override that is not taking looks identical to one that was never written, until
/// something says which of the four had the last word.
fn show_config(asked: SettingsArgs, cast_asked: CastArgs) -> Result<()> {
    // Reported as absent rather than fatal, exactly as `settle` treats it, or this could
    // not be used to work out what is wrong with a config file that will not parse.
    let configured = Config::load().ok();

    // Each group merges itself, because each has its own `overridden_by`; the reporting is
    // the only part that is the same for both.
    let general = [
        ("default", settings::Options::defaults()),
        (
            "config file",
            configured
                .as_ref()
                .map(|cfg| cfg.settings.clone())
                .unwrap_or_default(),
        ),
        ("environment", settings::Options::from_env()?),
        ("command line", asked.into()),
    ];
    let casting = [
        ("default", cast::Options::defaults()),
        (
            "config file",
            configured
                .as_ref()
                .map(|cfg| cfg.cast.clone())
                .unwrap_or_default(),
        ),
        ("environment", cast::Options::from_env()?),
        ("command line", cast_asked.into()),
    ];

    let merge = |layers: &[(&str, settings::Options)]| {
        layers
            .iter()
            .fold(settings::Options::default(), |below, (_, layer)| {
                below.overridden_by(layer.clone())
            })
    };
    let merge_cast = |layers: &[(&str, cast::Options)]| {
        layers
            .iter()
            .fold(cast::Options::default(), |below, (_, layer)| {
                below.overridden_by(layer.clone())
            })
    };

    let mut rows = settings::effective(&general, &merge(&general));
    // Prefixed because `name` and `port` mean nothing on their own, and because that is
    // how they are nested in the config file.
    rows.extend(
        settings::effective(&casting, &merge_cast(&casting))
            .into_iter()
            .map(|setting| settings::Setting {
                name: format!("cast.{}", setting.name),
                ..setting
            }),
    );

    match Config::path() {
        Ok(path) => println!("config file  {}", path.display()),
        Err(e) => println!("config file  not known: {e:#}"),
    }
    // The server is the other thing anyone opens this to check. The tokens that sit beside
    // it in the same file are deliberately never printed.
    let in_use = configured
        .as_ref()
        .and_then(|cfg| match cfg.chosen_jellyfin() {
            Some(known) => Some(known.base.as_str()),
            None => cfg.plex.server_uri.as_deref(),
        });
    match in_use {
        Some(uri) => println!("server       {uri}"),
        None => println!("server       none chosen yet"),
    }
    println!();

    let name = rows.iter().map(|s| s.name.len()).max().unwrap_or(0);
    let value = rows.iter().map(|s| s.value.len()).max().unwrap_or(0);
    for setting in rows {
        println!(
            "{:<name$}  {:<value$}  {}",
            setting.name, setting.value, setting.source
        );
    }
    Ok(())
}

fn settle(asked: SettingsArgs, floor: settings::Options) -> Result<settings::Settings> {
    // A config that cannot be read should not stop `shelfmpv login` from writing one, so
    // the layer below is skipped rather than the whole thing failing.
    let configured = Config::load().map(|cfg| cfg.settings).unwrap_or_default();

    Ok(floor
        .overridden_by(configured)
        .overridden_by(settings::Options::from_env()?)
        .overridden_by(asked.into())
        .settle())
}

/// How shelfmpv presents itself as a cast target, with the command line beating the
/// environment, and the environment beating the config file.
///
/// A Jellyfin server is handed back offering us to controllers itself; a Plex one needs
/// a cast target of our own starting, which is what the launch is for. It is there
/// whichever server is in use, since a switch to Plex needs it just the same.
fn castable(server: Server, asked: cast::Options) -> Result<(Server, Option<cast::plex::Launch>)> {
    let cfg = Config::load()?;
    let settings = cfg
        .cast
        .clone()
        .overridden_by(cast::Options::from_env()?)
        .overridden_by(asked)
        .settle();

    if !settings.enabled {
        return Ok((server, None));
    }
    let setup = cast::plex::Setup {
        player: cast::plex::Player::new(cfg.client_id, settings.name, settings.port),
        bind: settings.bind,
        interface: settings.interface,
    };
    let (server, target) = match server {
        Server::Jellyfin(jellyfin) => (
            Server::Jellyfin(jellyfin.castable(&setup.player.name)),
            None,
        ),
        // Without knowing which server the media came from, a controller cannot make
        // sense of our timeline, so there is nothing worth announcing.
        plex => {
            let target = (cfg.plex.server_id.clone())
                .map(|server_id| cast::plex::Target::new(server_id, plex.base()));
            (plex, target)
        }
    };
    Ok((server, Some(cast::plex::Launch { setup, target })))
}

async fn connect() -> Result<Server> {
    let mut cfg = Config::load()?;
    let http = Http::new(&cfg.client_id)?;

    match connect::reach(&http, &cfg).await? {
        connect::Reached::Cache(server) => {
            refresh_in_background(http, cfg);
            Ok(server)
        }
        connect::Reached::Given(server) => Ok(server),
        connect::Reached::Discovery { server, token } => {
            cfg.plex.cache_connection(server.base(), &token);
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
        let refreshed = plex::discover::discover(&http, &cfg.plex)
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

fn print_sections(sections: &[Section]) {
    for section in sections {
        let kind = match section.kind.as_str() {
            "" => "-",
            kind => kind,
        };
        println!("  {:<8} {:<10} {}", section.id, kind, section.title);
    }
}

fn print_items(page: &PageItems) {
    for item in &page.items {
        print_metadata_line(item);
    }
}

fn print_metadata_line(item: &Item) {
    let marker = match (item.is_watched(), item.progress()) {
        (_, Some(p)) if p > 0.0 => format!("{:>3.0}%", p * 100.0),
        (true, _) => "  ok".to_string(),
        _ => "   *".to_string(),
    };
    println!(
        "  {:<8} {} {:<9} {}",
        item.id.as_deref().unwrap_or("-"),
        marker,
        item.kind.as_deref().unwrap_or("-"),
        item.display_title()
    );
}

fn print_item_detail(server: &Server, item: &Item) {
    println!("{}", item.display_title());
    println!("  ratingKey: {}", item.id.as_deref().unwrap_or("-"));
    println!("  key:       {}", item.path.as_deref().unwrap_or("-"));
    println!("  duration:  {}", format_ms(item.duration_ms));
    println!("  offset:    {}", format_ms(item.offset_ms));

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
        match part.path.as_deref() {
            Some(key) => println!("  play url:  {}", server.file_url(key)),
            None => println!("  play url:  <no part key>"),
        }
        for stream in &part.streams {
            let kind = match stream.kind {
                Some(Track::Video) => "video",
                Some(Track::Audio) => "audio",
                Some(Track::Subtitle) => "sub",
                None => "?",
            };
            println!(
                "    [{}] {:<5} {} {}",
                stream.id.as_deref().unwrap_or("-"),
                kind,
                stream.title.as_deref().unwrap_or("-"),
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

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    fn parse(args: &[&str]) -> cast::Options {
        Cli::parse_from(std::iter::once("shelfmpv").chain(args.iter().copied()))
            .cast
            .into()
    }

    fn asked(args: &[&str]) -> settings::Options {
        Cli::parse_from(std::iter::once("shelfmpv").chain(args.iter().copied()))
            .settings
            .into()
    }

    #[test]
    fn the_command_line_hangs_together() {
        Cli::command().debug_assert();
    }

    #[test]
    fn saying_nothing_on_the_command_line_leaves_every_other_layer_alone() {
        assert_eq!(parse(&[]), cast::Options::default());
    }

    #[test]
    fn casting_can_be_pointed_anywhere_from_the_command_line() {
        let asked = parse(&[
            "--cast-name",
            "workshop",
            "--cast-bind",
            "127.0.0.1",
            "--cast-port",
            "32501",
            "--cast-interface",
            "192.168.68.81",
        ]);

        assert_eq!(
            asked,
            cast::Options {
                enabled: None,
                name: Some("workshop".into()),
                bind: Some(std::net::Ipv4Addr::LOCALHOST.into()),
                port: Some(32501),
                interface: Some(std::net::Ipv4Addr::new(192, 168, 68, 81)),
            }
        );
    }

    #[test]
    fn no_cast_refuses_rather_than_leaving_it_open() {
        assert_eq!(parse(&["--no-cast"]).enabled, Some(false));
    }

    #[test]
    fn a_port_that_is_not_a_port_is_refused_before_anything_starts() {
        assert!(Cli::try_parse_from(["shelfmpv", "--cast-port", "70000"]).is_err());
        assert!(Cli::try_parse_from(["shelfmpv", "--cast-bind", "over there"]).is_err());
    }

    /// The flags belong to the browsing session, so they have to survive alongside a
    /// subcommand rather than being swallowed by it.
    #[test]
    fn cast_flags_sit_beside_the_subcommands() {
        let cli = Cli::parse_from(["shelfmpv", "--cast-port", "32501", "sections"]);

        assert!(matches!(cli.command, Some(Command::Sections)));
        assert_eq!(cli.cast.cast_port, Some(32501));
    }

    #[test]
    fn saying_nothing_about_the_player_leaves_every_other_layer_alone() {
        assert_eq!(asked(&[]), settings::Options::default());
    }

    #[test]
    fn the_player_can_be_replaced_and_given_arguments() {
        let asked = asked(&[
            "--mpv",
            "/opt/mpv",
            "--mpv-arg",
            "--vo=gpu",
            "--mpv-arg",
            "--profile=fast",
            "--log",
            "shelfmpv=debug",
        ]);

        assert_eq!(asked.mpv.as_deref(), Some("/opt/mpv"));
        assert_eq!(
            asked.mpv_args,
            Some(vec!["--vo=gpu".into(), "--profile=fast".into()])
        );
        assert_eq!(asked.log.as_deref(), Some("shelfmpv=debug"));
    }

    /// An argument with a space in it is exactly what the environment cannot carry, so
    /// the flag has to take one argument whole rather than splitting it.
    #[test]
    fn an_mpv_argument_containing_a_space_survives() {
        assert_eq!(
            asked(&["--mpv-arg", "--force-media-title=The Thin Red Line"]).mpv_args,
            Some(vec!["--force-media-title=The Thin Red Line".into()])
        );
    }

    #[test]
    fn artwork_can_be_asked_for_or_refused_and_the_last_word_wins() {
        assert_eq!(asked(&["--posters"]).posters, Some(true));
        assert_eq!(asked(&["--no-posters"]).posters, Some(false));
        assert_eq!(asked(&["--no-posters", "--posters"]).posters, Some(true));
        assert_eq!(asked(&["--posters", "--no-posters"]).posters, Some(false));
    }

    #[test]
    fn the_mouse_can_be_taken_or_left_and_the_last_word_wins() {
        assert_eq!(asked(&["--mouse"]).mouse, Some(true));
        assert_eq!(asked(&["--no-mouse"]).mouse, Some(false));
        assert_eq!(asked(&["--mouse", "--no-mouse"]).mouse, Some(false));
        assert_eq!(asked(&["--no-mouse", "--mouse"]).mouse, Some(true));
        assert_eq!(asked(&[]).mouse, None, "and saying nothing asks nothing");
    }

    #[test]
    fn the_settings_flags_sit_beside_the_subcommands_too() {
        let cli = Cli::parse_from(["shelfmpv", "--log", "shelfmpv=trace", "sections"]);

        assert!(matches!(cli.command, Some(Command::Sections)));
        assert_eq!(cli.settings.log.as_deref(), Some("shelfmpv=trace"));
    }

    #[test]
    fn the_flags_may_also_come_after_the_subcommand() {
        let cli = Cli::parse_from([
            "shelfmpv",
            "serve",
            "--cast-port",
            "32501",
            "--mpv",
            "/opt/mpv",
        ]);

        assert!(matches!(cli.command, Some(Command::Serve)));
        assert_eq!(cli.cast.cast_port, Some(32501));
        assert_eq!(cli.settings.mpv.as_deref(), Some("/opt/mpv"));
    }
}
