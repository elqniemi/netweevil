use std::net::SocketAddr;
use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::{Args, Subcommand};
use netweevil_api::{
    ApiServeOptions, McpConfig, McpServeOptions, discover_console_dir, embedded_console_available,
    serve_mcp_stdio, serve_with_mcp,
};
use netweevil_persist::{WorkspacePaths, read_workspace_config};

#[derive(Subcommand, Debug)]
pub(crate) enum ApiCommand {
    /// Start the HTTP API and the web console.
    ///
    /// Without a dataset, the API starts in setup mode.
    Serve(ApiServeArgs),
}

#[derive(Args, Debug)]
pub(crate) struct ApiServeArgs {
    /// Dataset to load. Without it the selection saved in
    /// `.netweevil/workspace.json` is used, or the API starts in setup mode.
    #[arg(long, requires = "default_profile")]
    dataset: Option<String>,
    /// Routing profile file that requests use when they name no profile.
    #[arg(long, requires = "dataset")]
    default_profile: Option<PathBuf>,
    /// Address and port to listen on.
    #[arg(long, default_value = "127.0.0.1:8080")]
    bind: SocketAddr,
    /// Additional routing profile file to load; repeatable.
    #[arg(long = "profile")]
    profiles: Vec<PathBuf>,
    /// Id of an imported transit feed to load, `catalog:<region>/<name>` for
    /// a feed of the catalogue, or `catalog:<region>` for all feeds of a
    /// region; repeatable.
    #[arg(long = "transit-feed")]
    transit_feeds: Vec<String>,
    /// Historical traffic set (`netweevil traffic import`) for departure
    /// times; live updates work without one.
    #[arg(long, requires = "dataset")]
    traffic: Option<String>,
    #[command(flatten)]
    offline: crate::transit::catalog::OfflineArgs,
    /// Poll the GTFS Realtime sources of the loaded feeds (`netweevil transit
    /// realtime add`), for requests with `realtime`. The value is the number
    /// of seconds between two requests to a source, at least 30.
    #[arg(long, value_name = "SECONDS", num_args = 0..=1, default_missing_value = "60", value_parser = clap::value_parser!(u64).range(30..=86_400))]
    transit_realtime: Option<u64>,
    /// Built web console (`frontend/dist`) to serve at `/`; auto-detected.
    #[arg(long)]
    console_dir: Option<PathBuf>,
    /// Do not serve the MCP endpoint for AI agents at `/mcp`.
    #[arg(long)]
    no_mcp: bool,
    /// Offer the MCP tools that change state (imports, activation, traffic
    /// updates, layer edits, deletes). Without it MCP is read-only.
    #[arg(long)]
    mcp_allow_write: bool,
    /// Bearer token that MCP requests must send. The default is the
    /// environment variable `NETWEEVIL_MCP_TOKEN`. On an address that is not
    /// localhost, `/mcp` is served only with a token.
    #[arg(long, value_name = "TOKEN")]
    mcp_token: Option<String>,
    /// Browser origin that may call `/mcp` besides localhost; repeatable.
    #[arg(long = "mcp-allow-origin", value_name = "ORIGIN")]
    mcp_allow_origins: Vec<String>,
    /// Directory outside the workspace from which the MCP import tools may
    /// read source files; repeatable.
    #[arg(long = "mcp-import-dir", value_name = "DIR")]
    mcp_import_dirs: Vec<PathBuf>,
}

#[derive(Subcommand, Debug)]
pub(crate) enum McpCommand {
    /// Serve the Model Context Protocol on stdin and stdout.
    ///
    /// AI agent clients start this command and talk to it over the standard
    /// streams. The command answers at once and loads the dataset in the
    /// background. Logs go to stderr. Without `--dataset` it uses the
    /// selection saved in `.netweevil/workspace.json`. The HTTP form of the
    /// same server is the `/mcp` endpoint of `netweevil api serve`.
    Serve(McpServeArgs),
}

#[derive(Args, Debug)]
pub(crate) struct McpServeArgs {
    /// Dataset to load. Without it the selection saved in
    /// `.netweevil/workspace.json` is used.
    #[arg(long, requires = "default_profile")]
    dataset: Option<String>,
    /// Routing profile file that tools use when a call names no profile.
    #[arg(long, requires = "dataset")]
    default_profile: Option<PathBuf>,
    /// Additional routing profile file to load; repeatable.
    #[arg(long = "profile")]
    profiles: Vec<PathBuf>,
    /// Id of an imported transit feed to load; repeatable.
    #[arg(long = "transit-feed")]
    transit_feeds: Vec<String>,
    /// Historical traffic set for departure times.
    #[arg(long, requires = "dataset")]
    traffic: Option<String>,
    /// Workspace directory (the one that holds `.netweevil/`). The default
    /// is the current directory. Use it when the client cannot set the
    /// working directory of the command.
    #[arg(long, value_name = "DIR")]
    workspace: Option<PathBuf>,
    /// Offer the tools that change state (imports, activation, traffic
    /// updates, layer edits, deletes). Without it the server is read-only.
    #[arg(long)]
    allow_write: bool,
    /// Directory outside the workspace from which the import tools may read
    /// source files; repeatable.
    #[arg(long = "import-dir", value_name = "DIR")]
    import_dirs: Vec<PathBuf>,
    /// Target size of one tool response in characters (about 4 characters
    /// per token). Tools shorten lists to stay near it.
    #[arg(long, default_value_t = 16000, value_name = "CHARS")]
    response_chars: usize,
}

pub(crate) fn mcp_serve(paths: WorkspacePaths, args: McpServeArgs) -> Result<()> {
    let paths = match &args.workspace {
        Some(dir) => {
            // Relative profile paths and tool file paths start here.
            std::env::set_current_dir(dir)
                .with_context(|| format!("entering workspace directory {}", dir.display()))?;
            let dir = std::env::current_dir().context("resolving current directory")?;
            WorkspacePaths::discover(dir)?
        }
        None => paths,
    };
    let options = ApiServeOptions {
        // Not used on stdio.
        bind: SocketAddr::from(([127, 0, 0, 1], 0)),
        dataset_id: args.dataset,
        default_profile: args.default_profile,
        profiles: args.profiles,
        transit_feeds: args.transit_feeds,
        traffic: args.traffic,
        transit_realtime: None,
        console_dir: None,
    };
    let config = McpConfig {
        allow_write: args.allow_write,
        import_dirs: args.import_dirs,
        response_char_budget: args.response_chars.clamp(2000, 90_000),
        ..McpConfig::default()
    };
    let runtime = tokio::runtime::Runtime::new().context("creating MCP runtime")?;
    runtime.block_on(serve_mcp_stdio(paths, options, config))
}

/// `netweevil bootstrap`: the beginner entry point. Creates the workspace,
/// explains where files go, and serves the API plus web console in setup
/// mode so data, profiles and GTFS feeds can be added from the browser.
#[derive(Args, Debug)]
pub(crate) struct BootstrapArgs {
    /// Address and port to listen on.
    #[arg(long, default_value = "127.0.0.1:8080")]
    bind: SocketAddr,
    /// Built web console (`frontend/dist`) to serve at `/`; the copy embedded
    /// in this binary is used when present.
    #[arg(long)]
    console_dir: Option<PathBuf>,
    /// Do not open the console in the default browser.
    #[arg(long)]
    no_open: bool,
}

pub(crate) fn api_serve(paths: WorkspacePaths, args: ApiServeArgs) -> Result<()> {
    // Catalogue feeds are fetched before the service starts, for a window
    // around today; the saved selection then names the imported feeds.
    let transit_feeds = args.offline.resolve_all(&paths, &args.transit_feeds, &[])?;
    let mcp = McpServeOptions {
        enabled: !args.no_mcp,
        config: McpConfig {
            allow_write: args.mcp_allow_write,
            bearer_token: args
                .mcp_token
                .or_else(|| std::env::var("NETWEEVIL_MCP_TOKEN").ok())
                .filter(|token| !token.is_empty()),
            allowed_origins: args.mcp_allow_origins,
            import_dirs: args.mcp_import_dirs,
            ..McpConfig::default()
        },
    };
    run_server(
        paths,
        ApiServeOptions {
            bind: args.bind,
            dataset_id: args.dataset,
            default_profile: args.default_profile,
            profiles: args.profiles,
            transit_feeds,
            traffic: args.traffic,
            transit_realtime: args.transit_realtime,
            console_dir: args.console_dir,
        },
        false,
        mcp,
    )
}

pub(crate) fn bootstrap(paths: WorkspacePaths, args: BootstrapArgs) -> Result<()> {
    if !args.no_open {
        open_browser_later(format!("http://{}/", display_host(args.bind)));
    }
    run_server(
        paths,
        ApiServeOptions {
            bind: args.bind,
            dataset_id: None,
            default_profile: None,
            profiles: Vec::new(),
            transit_feeds: Vec::new(),
            traffic: None,
            transit_realtime: None,
            console_dir: args.console_dir,
        },
        true,
        McpServeOptions::default(),
    )
}

fn run_server(
    paths: WorkspacePaths,
    options: ApiServeOptions,
    banner: bool,
    mcp: McpServeOptions,
) -> Result<()> {
    if banner {
        print_bootstrap_banner(&paths, &options)?;
    }
    let runtime = tokio::runtime::Runtime::new().context("creating API runtime")?;
    runtime.block_on(serve_with_mcp(paths, options, mcp))
}

/// `0.0.0.0` listens everywhere but is not a browsable address.
fn display_host(bind: SocketAddr) -> String {
    if bind.ip().is_unspecified() {
        format!("127.0.0.1:{}", bind.port())
    } else {
        bind.to_string()
    }
}

/// Opens the console once the server has had a moment to bind. Failures are
/// silent: the URL is printed in the banner either way.
fn open_browser_later(url: String) {
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(900));
        #[cfg(target_os = "windows")]
        let result = std::process::Command::new("cmd")
            .args(["/C", "start", "", &url])
            .spawn();
        #[cfg(target_os = "macos")]
        let result = std::process::Command::new("open").arg(&url).spawn();
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        let result = std::process::Command::new("xdg-open").arg(&url).spawn();
        let _ = result;
    });
}

fn print_bootstrap_banner(paths: &WorkspacePaths, options: &ApiServeOptions) -> Result<()> {
    let console = options.console_dir.clone().or_else(|| {
        if embedded_console_available() {
            None
        } else {
            discover_console_dir(&paths.root)
        }
    });
    let saved = read_workspace_config(paths)?;
    eprintln!("NetWeevil bootstrap");
    eprintln!("  workspace root : {}", paths.root.display());
    eprintln!("  state directory: {}", paths.state_dir.display());
    eprintln!("  everything NetWeevil writes goes under the state directory:");
    for location in paths.locations().iter().skip(1) {
        eprintln!("    {:<18} {}", location.key, location.path);
    }
    match saved {
        Some(saved) => eprintln!(
            "  saved selection: dataset '{}', profile {}, {} transit feed(s)",
            saved.dataset_id,
            saved.default_profile,
            saved.transit_feeds.len()
        ),
        None => eprintln!("  saved selection: none yet (setup mode)"),
    }
    let host = display_host(options.bind);
    match console {
        Some(dir) => eprintln!(
            "  console        : http://{host}/  (from {})",
            dir.display()
        ),
        None if embedded_console_available() => {
            eprintln!("  console        : http://{host}/  (built into this executable)")
        }
        None => eprintln!(
            "  console        : not built. Run `pnpm install && pnpm build` in frontend/ and rebuild, or `pnpm dev` there and open http://localhost:5173/"
        ),
    }
    eprintln!("  api            : http://{host}/v1/service");
    eprintln!("  stop           : press Ctrl+C in this window");
    eprintln!(
        "Open the console and use Setup (bottom left) to add a street network, profiles and GTFS feeds."
    );
    Ok(())
}
