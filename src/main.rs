use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};

use shelfmpv::cast;
use shelfmpv::config::Config;
use shelfmpv::connect;
use shelfmpv::jellyfin;
use shelfmpv::logging;
use shelfmpv::media::{Item, PageItems, Section, Track};
use shelfmpv::plex::{self, auth, Http, Page};
use shelfmpv::quality;
use shelfmpv::serve;
use shelfmpv::server::Server;
use shelfmpv::settings;
use shelfmpv::state::{Chosen, JellyfinServer, State};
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

#[derive(clap::Args, Clone)]
struct SettingsArgs {
    /// Use a different config file [env: SHELFMPV_CONFIG]
    #[arg(long, value_name = "PATH", global = true)]
    config: Option<std::path::PathBuf>,
    /// Player to run instead of mpv
    #[arg(long, value_name = "PATH", global = true)]
    mpv: Option<String>,
    /// Extra argument to hand to mpv; repeat for more than one
    // mpv args start with a hyphen, which clap would otherwise read as the next flag.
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
    /// Show the name, large, while the server is being reached
    #[arg(long, overrides_with = "no_splash", global = true)]
    splash: bool,
    /// Show only the spinner while the server is being reached
    #[arg(long, overrides_with = "splash", global = true)]
    no_splash: bool,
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
            mpv_args: (!args.mpv_args.is_empty()).then_some(args.mpv_args),
            posters: either(args.posters, args.no_posters),
            skip_intro: either(args.skip_intro, args.no_skip_intro),
            skip_intro_always: either(args.skip_intro_always, args.no_skip_intro_always),
            skip_credits: either(args.skip_credits, args.no_skip_credits),
            hide_shelves: (!args.hide_shelves.is_empty()).then_some(args.hide_shelves),
            quality: args.quality,
            mouse: either(args.mouse, args.no_mouse),
            splash: either(args.splash, args.no_splash),
            log: args.log,
            log_file: args.log_file,
        }
    }
}

fn either(yes: bool, no: bool) -> Option<bool> {
    match (yes, no) {
        (true, false) => Some(true),
        (false, true) => Some(false),
        _ => None,
    }
}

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
        /// Sign in at an explicit URL as this user. The password is asked for unless given.
        #[arg(long, requires = "url")]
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
    /// Sign in to plex.tv or to a Jellyfin server.
    Login {
        #[command(subcommand)]
        to: LoginTo,
    },
    /// Forget the sign-in for the server in use: the plex.tv account, or the one Jellyfin
    /// server.
    Logout,
    /// List every server known: the plex.tv account's, and the Jellyfin ones signed in to.
    Servers,
    /// Choose which server to use, by name or machine identifier.
    UseServer {
        #[arg(required_unless_present = "all")]
        server: Option<String>,
        /// Browse every Plex server on the account at once. Other commands keep to one: the
        /// server chosen before, or the most preferred.
        #[arg(long, conflicts_with = "server")]
        all: bool,
    },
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

    if let Some(path) = &cli.settings.config {
        std::env::set_var("SHELFMPV_CONFIG", path);
    }

    let floor = match cli.command {
        Some(Command::Serve) => settings::Options {
            log: Some("shelfmpv=info".into()),
            ..Default::default()
        },
        _ => settings::Options::default(),
    };
    let settings = settle(cli.settings.clone(), floor)?;
    let records = match cli.command {
        None => Some(logging::in_app(
            &settings.log,
            logging::sink(&settings.log_file),
        )?),
        _ => {
            logging::to_stderr(&settings.log)?;
            if cli.settings.log_file.is_some() {
                tracing::warn!(
                    "--log-file applies to the browsing session; this command logs to stderr"
                );
            }
            None
        }
    };
    tracing::debug!("started");
    State::warn_about_sign_ins_in_config()?;

    match cli.command {
        Some(Command::Login { to: LoginTo::Plex }) => login_plex().await,
        Some(Command::Login {
            to:
                LoginTo::Jellyfin {
                    url,
                    user,
                    password,
                    api_key,
                },
        }) => login_jellyfin(url, user, password, api_key).await,
        Some(Command::Logout) => logout(),
        Some(Command::Config) => show_config(cli.settings, cli.cast),
        Some(Command::Servers) => servers().await,
        Some(Command::UseServer { server, .. }) => match server {
            Some(server) => use_server(&server).await,
            None => use_all_servers().await,
        },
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
            let cast = cli.cast.into();
            ui::run(
                open(cast),
                settings,
                records.expect("the browsing session records its logs"),
            )
            .await
        }
    }
}

async fn login_plex() -> Result<()> {
    let mut state = State::load()?;
    let http = Http::new(&state.client_id)?;

    match state.plex.token.clone() {
        Some(token) if auth::validate(&http, &token).await? => println!("Already signed in."),
        stored => {
            if stored.is_some() {
                println!("Stored token was rejected, signing in again.");
            }
            let pin = auth::create_pin(&http).await?;
            let url = auth::auth_url(&state.client_id, &pin.code);

            println!("Open this URL and approve access:\n\n  {url}\n");
            if let Err(e) = open_browser(&url) {
                tracing::warn!(error = format!("{e:#}"), "could not open a browser");
            }
            println!("Waiting for approval...");

            let token = auth::poll_pin(&http, &pin).await?;
            state = state.update(|current| {
                current.sign_out_of_plex();
                current.plex.token = Some(token);
            })?;
            println!("Signed in. Token stored at {}", State::path()?.display());
        }
    }

    let resources = http.resources(state.plex.token()?).await?;
    match resources.as_slice() {
        [] => println!("No servers found on this account."),
        [only] => {
            state.update(|current| current.choose_plex(&only.client_identifier))?;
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

async fn login_jellyfin(
    url: Option<String>,
    user: Option<String>,
    password: Option<String>,
    api_key: Option<String>,
) -> Result<()> {
    let state = State::load()?;
    let http = jellyfin::Http::for_login(&state.client_id)?;
    let discovered = url.is_none();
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
    let name = info
        .server_name
        .clone()
        .unwrap_or_else(|| jellyfin::shown(&base));

    if let Some(known) = state.jellyfin.iter().find(|known| known.id == info.id) {
        if known.base != base && discovered {
            bail!("Jellyfin address changed; verify the address and run `shelfmpv login jellyfin <url>`");
        }
        if known.base == base
            && user.is_none()
            && jellyfin::auth::validate(&http, &base, &known.token).await?
        {
            let server = JellyfinServer {
                name: name.clone(),
                ..known.clone()
            };
            state.update(|current| current.choose_jellyfin(server))?;
            println!("Already signed in to '{name}'.");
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
        (None, _, _) if discovered => bail!(
            "QuickConnect is off; verify the address and run `shelfmpv login jellyfin <url>` before entering a password"
        ),
        (None, _, _) => {
            println!("'{name}' has QuickConnect turned off, so it takes a name and password.");
            let user = prompt("User", false)?;
            let password = prompt("Password", true)?;
            jellyfin::auth::by_name(&http, &base, &user, &password).await?
        }
    };

    if account.server_id.as_ref().is_some_and(|id| id != &info.id) {
        bail!("Jellyfin server identity changed during sign-in");
    }
    let who = account.user_name.as_deref().unwrap_or("you");
    let server = JellyfinServer {
        id: info.id,
        name: name.clone(),
        base,
        user_id: account.user_id,
        token: account.token,
    };
    state.update(|current| current.choose_jellyfin(server))?;
    println!(
        "Signed in to '{name}' as {who}. Stored at {}",
        State::path()?.display()
    );
    Ok(())
}

fn prompt(label: &str, hidden: bool) -> Result<String> {
    use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
    use ratatui::crossterm::terminal;
    use std::io::{IsTerminal, Write};

    print!("{label}: ");
    std::io::stdout().flush()?;
    if !hidden || !std::io::stdin().is_terminal() {
        let mut line = String::new();
        std::io::stdin()
            .read_line(&mut line)
            .context("reading from the terminal")?;
        return Ok(line.trim_end_matches(['\r', '\n']).to_string());
    }

    // In raw mode ^C is a key, not a signal; leave with the terminal restored, or echo stays off.
    terminal::enable_raw_mode()?;
    let mut line = String::new();
    let read = loop {
        match event::read() {
            Ok(Event::Key(key)) if key.kind == KeyEventKind::Press => match key.code {
                KeyCode::Enter => break Ok(true),
                KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    break Ok(false)
                }
                KeyCode::Backspace => {
                    if line.pop().is_some() {
                        print!("\x08 \x08");
                    }
                }
                KeyCode::Char(c) => {
                    line.push(c);
                    print!("*");
                }
                _ => {}
            },
            Ok(_) => {}
            Err(e) => break Err(e),
        }
        let _ = std::io::stdout().flush();
    };
    terminal::disable_raw_mode()?;
    println!();
    match read.context("reading from the terminal")? {
        true => Ok(line),
        false => std::process::exit(130),
    }
}

fn logout() -> Result<()> {
    let state = State::load()?;
    match state.chosen_jellyfin() {
        Some(known) => {
            state.update(|current| current.sign_out_of_jellyfin(&known.id))?;
            println!("Signed out of '{}'.", known.name);
        }
        None => {
            state.update(State::sign_out_of_plex)?;
            println!("Signed out. Client identifier kept so progress stays attributed.");
        }
    }
    Ok(())
}

async fn servers() -> Result<()> {
    let state = State::load()?;

    for known in &state.jellyfin {
        let selected = state.server == Some(Chosen::Jellyfin(known.id.clone()));
        println!(
            "{} {} (jellyfin, {})",
            if selected { "*" } else { " " },
            known.name,
            known.id
        );
        println!("      {}", jellyfin::shown(&known.base));
    }
    if state.plex.token.is_none() && !state.jellyfin.is_empty() {
        return Ok(());
    }

    let http = Http::new(&state.client_id)?;
    let resources = http.resources(state.plex.token()?).await?;
    let plex_in_use = !matches!(state.server, Some(Chosen::Jellyfin(_)));

    for resource in &resources {
        let selected = plex_in_use
            && state.plex.server_id.as_deref() == Some(resource.client_identifier.as_str());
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
    let state = State::load()?;
    let jellyfin = state
        .jellyfin
        .iter()
        .find(|known| known.name.eq_ignore_ascii_case(needle) || known.id == needle);
    if let Some(known) = jellyfin {
        state.update(|current| current.choose_jellyfin(known.clone()))?;
        println!("Using server '{}'.", known.name);
        return Ok(());
    }
    if state.plex.token.is_none() {
        bail!("no server matching '{needle}'");
    }

    let http = Http::new(&state.client_id)?;
    let resources = http.resources(state.plex.token()?).await?;

    let found = resources
        .iter()
        .find(|r| r.name.eq_ignore_ascii_case(needle) || r.client_identifier == needle)
        .with_context(|| format!("no server matching '{needle}'"))?;

    state.update(|current| current.choose_plex(&found.client_identifier))?;
    println!("Using server '{}'.", found.name);
    Ok(())
}

async fn use_all_servers() -> Result<()> {
    let state = State::load()?;
    let mut reaching = connect::Reaching::start(Http::new(&state.client_id)?, state);
    reaching.list().await?;
    reaching.choose().await?;
    println!("Using all Plex servers.");
    Ok(())
}

fn show_config(asked: SettingsArgs, cast_asked: CastArgs) -> Result<()> {
    let configured = Config::load()?;
    let state = State::load()?;

    let general = [
        ("default", settings::Options::defaults()),
        ("config file", configured.settings.clone()),
        ("environment", settings::Options::from_env()?),
        ("command line", asked.into()),
    ];
    let casting = [
        ("default", cast::Options::defaults()),
        ("config file", configured.cast.clone()),
        ("environment", cast::Options::from_env()?),
        ("command line", cast_asked.into()),
    ];

    let merged = general
        .iter()
        .fold(settings::Options::default(), |below, (_, layer)| {
            below.overridden_by(layer.clone())
        });
    let merged_cast = casting
        .iter()
        .fold(cast::Options::default(), |below, (_, layer)| {
            below.overridden_by(layer.clone())
        });

    let mut rows = settings::effective(&general, &merged);
    rows.extend(
        settings::effective(&casting, &merged_cast)
            .into_iter()
            .map(|setting| settings::Setting {
                name: format!("cast.{}", setting.name),
                ..setting
            }),
    );

    println!("config file  {}", Config::path()?.display());
    println!("state file   {}", State::path()?.display());
    let in_use = match state.chosen_jellyfin() {
        Some(known) => Some(jellyfin::shown(&known.base)),
        None => state.plex.server_uri.clone(),
    };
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
    Ok(floor
        .overridden_by(Config::load()?.settings)
        .overridden_by(settings::Options::from_env()?)
        .overridden_by(asked.into())
        .settle())
}

async fn open(cast: cast::Options) -> Result<(ui::Opened, Option<cast::plex::Launch>)> {
    let state = State::load()?;
    if !state.uses_all_plex() {
        let (server, castable) = castable(connect().await?, cast)?;
        let account = Box::new(state.plex);
        return Ok((ui::Opened::One(server, account), castable));
    }
    let setup = cast_setup(&state, cast)?;
    let mut reaching = connect::Reaching::start(Http::new(&state.client_id)?, state);
    reaching.any().await?;
    let castable = setup.map(|setup| cast::plex::Launch {
        setup,
        target: Some(reaching.cast_target()),
    });
    Ok((ui::Opened::AllPlex(Box::new(reaching)), castable))
}

fn cast_setup(state: &State, asked: cast::Options) -> Result<Option<cast::plex::Setup>> {
    let settings = Config::load()?
        .cast
        .overridden_by(cast::Options::from_env()?)
        .overridden_by(asked)
        .settle();

    Ok(settings.enabled.then(|| cast::plex::Setup {
        player: cast::plex::Player::new(&state.client_id, settings.name, settings.port),
        bind: settings.bind,
        interface: settings.interface,
    }))
}

fn castable(server: Server, asked: cast::Options) -> Result<(Server, Option<cast::plex::Launch>)> {
    let state = State::load()?;
    let Some(setup) = cast_setup(&state, asked)? else {
        return Ok((server, None));
    };
    let (server, target) = match server {
        Server::Jellyfin(jellyfin) => (
            Server::Jellyfin(jellyfin.castable(&setup.player.name)),
            None,
        ),
        plex => {
            let target = (state.plex.server_id.clone())
                .map(|server_id| cast::plex::Target::new(server_id, plex.base()));
            (plex, target)
        }
    };
    Ok((server, Some(cast::plex::Launch { setup, target })))
}

#[tracing::instrument(level = "debug", skip_all)]
async fn connect() -> Result<Server> {
    let state = State::load()?;
    let http = Http::new(&state.client_id)?;

    match connect::reach(&http, &state).await? {
        connect::Reached::Cache(server) => {
            refresh_in_background(http, state);
            Ok(server)
        }
        connect::Reached::Given(server) => Ok(server),
        connect::Reached::Discovery { server, id, token } => {
            state.update(|current| {
                current.server = Some(Chosen::Plex);
                current.plex.select_server(&id);
                current.plex.cache_connection(server.base(), &token);
            })?;
            Ok(server)
        }
    }
}

fn refresh_in_background(http: Http, state: State) {
    tokio::spawn(async move {
        let refreshed = plex::discover::discover(&http, &state.plex)
            .await
            .and_then(|(server, token)| connect::remember(&state, &server.base, &token));

        if let Err(e) = refreshed {
            tracing::debug!(error = format!("{e:#}"), "background rediscovery failed");
        }
    });
}

fn open_browser(url: &str) -> Result<()> {
    let url = url::Url::parse(url)?;
    let mut command = if cfg!(target_os = "macos") {
        std::process::Command::new("open")
    } else if cfg!(windows) {
        let mut command = std::process::Command::new("rundll32");
        command.arg("url.dll,FileProtocolHandler");
        command
    } else {
        std::process::Command::new("xdg-open")
    };
    command
        .arg(url.as_str())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .with_context(|| format!("running {:?}", command.get_program()))?;
    Ok(())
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
            Some(key) => match server.file_url(key) {
                Ok(url) => println!("  play url:  {}", jellyfin::shown(&url)),
                Err(e) => println!("  play url:  <{e}>"),
            },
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
    fn login_has_to_name_plex_or_jellyfin() {
        assert!(Cli::try_parse_from(["shelfmpv", "login"]).is_err());
        assert!(Cli::try_parse_from(["shelfmpv", "login", "plex"]).is_ok());
        assert!(Cli::try_parse_from(["shelfmpv", "login", "jellyfin"]).is_ok());
    }

    #[test]
    fn jellyfin_credentials_require_an_explicit_address() {
        for flag in ["--password", "--api-key"] {
            assert!(Cli::try_parse_from([
                "shelfmpv", "login", "jellyfin", "--user", "ana", flag, "test"
            ])
            .is_err());
            assert!(Cli::try_parse_from([
                "shelfmpv",
                "login",
                "jellyfin",
                "https://example.org",
                "--user",
                "ana",
                flag,
                "test"
            ])
            .is_ok());
        }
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
