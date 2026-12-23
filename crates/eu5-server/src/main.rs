#![recursion_limit = "256"]

mod http;
mod mcp;
mod state;

use clap::{Parser, Subcommand};
use eu5_bridge::compiler::{bridge_status, IDLE_POLL_SCRIPT};
use eu5_core::AppConfig;
use eu5_knowledge::{evaluate_formula, EvalContext};
use eu5_parser::read_save_summary;
use eu5_state::list_saves;
use state::AppState;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use walkdir::WalkDir;

#[derive(Parser)]
#[command(name = "eu5-api", version, about = "Pure-Rust EU5 Native Engine Bridge & Reflection Platform")]
struct Cli {
    #[arg(long, global = true, help = "Path to eu5-api.toml")]
    config: Option<PathBuf>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Run unified HTTP REST + OpenAPI + WebSocket/SSE + HTTP MCP server
    Serve {
        #[arg(long)]
        bind: Option<String>,
    },
    /// Run MCP JSON-RPC 2.0 server over stdio
    Mcp,
    /// Print detected EU5 paths, version, reflection counts, and diagnostics
    Info,
    /// Search reflected game entities across all common/* categories
    Search {
        query: String,
        #[arg(long)]
        category: Option<String>,
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// Inspect or evaluate EU5 script_values formulas
    Formula {
        #[command(subcommand)]
        sub: FormulaCmd,
    },
    /// List or inspect local EU5 save files
    Saves {
        #[command(subcommand)]
        sub: SavesCmd,
    },
    /// Check or install the invisible 0x0 EU5 companion bridge mod
    Mod {
        #[command(subcommand)]
        sub: ModCmd,
    },
}

#[derive(Subcommand)]
enum FormulaCmd {
    Show { id: String },
    Eval {
        id: String,
        #[arg(long = "var")]
        vars: Vec<String>,
        #[arg(long = "flag")]
        flags: Vec<String>,
        #[arg(long = "scope")]
        scopes: Vec<String>,
    },
}

#[derive(Subcommand)]
enum SavesCmd {
    List,
    Inspect { filename: String },
}

#[derive(Subcommand)]
enum ModCmd {
    Status,
    Install,
    Uninstall,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let is_mcp_stdio = matches!(cli.command, Commands::Mcp);

    // Strictly route logs to stderr so MCP stdout remains pure JSON-RPC
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(if is_mcp_stdio { "warn" } else { "info" })
        .init();

    let cfg = AppConfig::load_or_default(cli.config.as_deref());

    match cli.command {
        Commands::Serve { bind } => {
            let bind_addr = bind.unwrap_or_else(|| cfg.bind_addr.clone());
            let app_state = AppState::bootstrap(cfg, true)?;
            tracing::info!(
                "Loaded EU5 {:?}: {} categories, {} entities, {} defines, {} formulas, {} gui files in {} ms (diagnostics: {})",
                app_state.kb.stats.game_version,
                app_state.kb.stats.categories_count,
                app_state.kb.stats.entities_count,
                app_state.kb.stats.defines_count,
                app_state.kb.stats.formulas_count,
                app_state.kb.stats.gui_files_scanned,
                app_state.kb.stats.load_time_ms,
                app_state.kb.stats.parse_diagnostics_count,
            );
            let app = http::build_router(app_state);
            let listener = tokio::net::TcpListener::bind(&bind_addr).await?;
            tracing::info!("eu5-api listening on http://{bind_addr} (docs: /docs, mcp: /mcp)");
            axum::serve(listener, app).await?;
        }
        Commands::Mcp => {
            let app_state = AppState::bootstrap(cfg, true)?;
            let stdin = BufReader::new(tokio::io::stdin());
            let mut lines = stdin.lines();
            let mut stdout = tokio::io::stdout();
            while let Some(line) = lines.next_line().await? {
                let trimmed = line.trim().trim_start_matches('\u{FEFF}').trim();
                if trimmed.is_empty() {
                    continue;
                }
                let msg = match serde_json::from_str::<serde_json::Value>(trimmed) {
                    Ok(v) => v,
                    Err(e) => {
                        let err_resp = serde_json::json!({
                            "jsonrpc": "2.0",
                            "id": null,
                            "error": { "code": -32700, "message": format!("Parse error: {e}") }
                        });
                        let mut out = serde_json::to_string(&err_resp)?;
                        out.push('\n');
                        stdout.write_all(out.as_bytes()).await?;
                        stdout.flush().await?;
                        continue;
                    }
                };
                if let Some(resp) = mcp::handle_rpc(&app_state, msg).await {
                    let mut out = serde_json::to_string(&resp)?;
                    out.push('\n');
                    stdout.write_all(out.as_bytes()).await?;
                    stdout.flush().await?;
                }
            }
        }
        Commands::Info => {
            let app_state = AppState::bootstrap(cfg, false)?;
            let bs = bridge_status(
                app_state.config.resolved_user_data_dir().as_deref(),
                app_state.config.resolved_bridge_mod_dir().as_deref(),
            );
            let saves_count = app_state
                .config
                .resolved_user_data_dir()
                .map(|u| list_saves(&u).len())
                .unwrap_or(0);
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "stats": app_state.kb.stats,
                    "saves_detected": saves_count,
                    "bridge": bs,
                    "engine_docs": app_state.kb.engine_docs.status,
                    "parse_diagnostics_sample": app_state.kb.parse_diagnostics.iter().take(15).collect::<Vec<_>>(),
                }))?
            );
        }
        Commands::Search {
            query,
            category,
            limit,
        } => {
            let app_state = AppState::bootstrap(cfg, false)?;
            let hits = app_state.kb.search(&query, category.as_deref(), limit);
            println!("{}", serde_json::to_string_pretty(&hits)?);
        }
        Commands::Formula { sub } => {
            let app_state = AppState::bootstrap(cfg, false)?;
            match sub {
                FormulaCmd::Show { id } => {
                    if let Some(f) = app_state.kb.formulas.get(&id) {
                        println!("{}", serde_json::to_string_pretty(f)?);
                    } else {
                        anyhow::bail!("Formula '{id}' not found");
                    }
                }
                FormulaCmd::Eval {
                    id,
                    vars,
                    flags,
                    scopes,
                } => {
                    let mut vmap = HashMap::new();
                    for kv in vars {
                        if let Some((k, v)) = kv.split_once('=') {
                            vmap.insert(k.to_string(), v.parse::<f64>()?);
                        }
                    }
                    let mut fmap = HashMap::new();
                    for kv in flags {
                        if let Some((k, v)) = kv.split_once('=') {
                            fmap.insert(k.to_string(), matches!(v, "true" | "yes" | "1"));
                        }
                    }
                    let mut smap = HashMap::new();
                    for kv in scopes {
                        if let Some((k, v)) = kv.split_once('=') {
                            smap.insert(k.to_string(), v.to_string());
                        }
                    }
                    let ctx = EvalContext {
                        vars: vmap,
                        flags: fmap,
                        scopes: smap,
                    };
                    if let Some(res) = evaluate_formula(&id, &ctx, &app_state.kb) {
                        println!("{}", serde_json::to_string_pretty(&res)?);
                    } else {
                        anyhow::bail!("Formula '{id}' not found");
                    }
                }
            }
        }
        Commands::Saves { sub } => {
            let Some(udir) = cfg.resolved_user_data_dir() else {
                anyhow::bail!("EU5 user_data_dir not detected");
            };
            match sub {
                SavesCmd::List => {
                    println!("{}", serde_json::to_string_pretty(&list_saves(&udir))?);
                }
                SavesCmd::Inspect { filename } => {
                    let p = udir.join("save games").join(&filename);
                    let sum = read_save_summary(&p)?;
                    println!("{}", serde_json::to_string_pretty(&sum)?);
                }
            }
        }
        Commands::Mod { sub } => {
            let bs = bridge_status(
                cfg.resolved_user_data_dir().as_deref(),
                cfg.resolved_bridge_mod_dir().as_deref(),
            );
            match sub {
                ModCmd::Status => {
                    println!("{}", serde_json::to_string_pretty(&bs)?);
                }
                ModCmd::Install => {
                    let src = find_mod_template()?;
                    println!("{}", run_mod_install(&cfg, &src)?);
                }
                ModCmd::Uninstall => {
                    println!("{}", run_mod_uninstall(&cfg)?);
                }
            }
        }
    }

    Ok(())
}

fn find_mod_template() -> anyhow::Result<PathBuf> {
    let cwd = std::env::current_dir()?;
    let c1 = cwd.join("mod").join("eu5-bridge-mod");
    if c1.exists() {
        return Ok(c1);
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let c2 = dir.join("mod").join("eu5-bridge-mod");
            if c2.exists() {
                return Ok(c2);
            }
            if let Some(p3) = dir.parent().and_then(|d| d.parent()) {
                let c3 = p3.join("mod").join("eu5-bridge-mod");
                if c3.exists() {
                    return Ok(c3);
                }
            }
        }
    }
    anyhow::bail!("Could not locate mod/eu5-bridge-mod template directory")
}

const EVENT_HOOK_PATH: &str = "in_game/common/on_action/eu5_api_on_actions.txt";
const EVENT_HOOKS: &[u8] = include_bytes!("../../../mod_templates/eu5_api_on_actions.txt");
const LEGACY_HOOKS: &str = include_str!("legacy/eu5_api_on_actions_v5_2.txt");

fn install_mod_files(src: &Path, dst: &Path) -> anyhow::Result<()> {
    for entry in WalkDir::new(src) {
        let entry = entry?;
        let rel = entry.path().strip_prefix(src)?;
        // The legacy mod template only contains comments here. Never copy it
        // over a working event stream or a user's custom on_action script.
        if rel == Path::new(EVENT_HOOK_PATH) {
            continue;
        }
        let target = dst.join(rel);
        if entry.file_type().is_dir() {
            fs::create_dir_all(&target)?;
        } else {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::copy(entry.path(), &target)?;
        }
    }
    let hooks = dst.join(EVENT_HOOK_PATH);
    let existing = match fs::read_to_string(&hooks) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.into()),
    };
    let placeholder = existing.trim_start_matches('\u{FEFF}').lines().all(|line| {
        let line = line.trim();
        line.is_empty() || line.starts_with('#')
    });
    // Compare the complete shipped v5.2 script, allowing LF/CRLF differences.
    if placeholder || existing.lines().eq(LEGACY_HOOKS.lines()) {
        fs::create_dir_all(hooks.parent().unwrap())?;
        fs::write(hooks, EVENT_HOOKS)?;
    }
    Ok(())
}

fn inject_dispatch_slot(vanilla: &str) -> anyhow::Result<String> {
    let mut out = vanilla.to_string();
    if !out.contains("eu5_api_dispatch_slot") {
        let anchor = "name = \"ingame_topbar\"";
        let Some(idx) = out.find(anchor) else {
            anyhow::bail!("Could not locate anchor `{anchor}` in ingame_topbar.gui");
        };
        let line_end = out[idx..]
            .find('\n')
            .map(|off| idx + off + 1)
            .unwrap_or(out.len());
        out.insert_str(line_end, "\teu5_api_dispatch_slot = {}\n");
    }
    if !out.contains("eu5_api_ingame_cmd") {
        let anchor = "eu5_api_dispatch_slot = {}";
        if let Some(idx) = out.find(anchor) {
            let line_end = out[idx..]
                .find('\n')
                .map(|off| idx + off + 1)
                .unwrap_or(out.len());
            out.insert_str(line_end, "\teu5_api_ingame_cmd = {}\n");
        }
    }
    Ok(out)
}

fn inject_line_after(vanilla: &str, marker: &str, anchor: &str, snippet: &str) -> anyhow::Result<String> {
    if vanilla.contains(marker) {
        return Ok(vanilla.to_string());
    }
    let Some(idx) = vanilla.find(anchor) else {
        anyhow::bail!("Could not locate anchor `{anchor}`");
    };
    let anchor_end = idx + anchor.len();
    let line_end = vanilla[anchor_end..]
        .find('\n')
        .map(|off| anchor_end + off + 1)
        .unwrap_or(vanilla.len());
    let mut out = String::with_capacity(vanilla.len() + snippet.len() + 4);
    out.push_str(&vanilla[..line_end]);
    out.push_str(snippet);
    out.push_str(&vanilla[line_end..]);
    Ok(out)
}

// The option rows are built after the window. Capture their visible text in a
// window-specific buffer, then report once on the next animation tick.
const OPTION_BUFFER: &str = "Concatenate('eu5_api_options_', EventWindow.GetEventKey)";
const EVENT_SCOPE: &str = "GuiScope.SetRoot(GetPlayer.MakeScope).AddScope('eu5_evt_key', MakeScopeFlag(EventWindow.GetEventKey))";

fn option_observer(template: &str) -> String {
    // EventOption exposes KeyEndWith, but has no method returning its full key.
    let key = eu5_state::watcher::DIALOG_CHOICE_KEYS
        .iter()
        .rev()
        .fold("'unknown'".to_string(), |rest, k| {
            format!("Select_CString(EventOption.KeyEndWith('.{k}'), '{k}', {rest})")
        });
    format!(
        r#"		widget = {{
			name = "eu5_api_capture_{template}"
			size = {{ 0 0 }}
			alwaystransparent = yes
			state = {{
				name = eu5_api_option_ready
				trigger_when = "[ShouldShowMessages]"
				duration = 0
				on_start = "[GetVariableSystem.Set({OPTION_BUFFER}, Concatenate(GetVariableSystem.Get({OPTION_BUFFER}), Concatenate('@@EU5_CHOICE:', Concatenate({key}, Concatenate('|', EventOption.GetText)))))]"
			}}
		}}
"#
    )
}

// Give reporting its own zero-size widget so its state cannot replace
// vanilla animations or be gated by the optional auto-selection state.
fn dialog_observer(widget: &str, window: &str) -> String {
    if matches!(window, "message" | "battle") {
        return format!(
            r#"	widget = {{
		name = "eu5_api_dialog_{widget}"
		size = {{ 0 0 }}
		alwaystransparent = yes
		state = {{
			name = _show
			trigger_on_create = yes
			duration = 0
			on_start = "[GetVariableSystem.Set('eu5_api_popup_title', MessagePopup.GetTitle)]"
			on_start = "[GetScriptedGui('eu5_api_log_dialog_{window}').Execute(GuiScope.SetRoot(GetPlayer.MakeScope).End)]"
		}}
	}}
"#
        );
    }
    // Scripted GUIs may run after several windows have queued their logs.
    // Pass the event key by value and copy its text before clearing the grid.
    let (prepare, title, clear) = if matches!(window, "standard" | "expedition") {
        (
            format!("\n\t\t\ton_start = \"[GetVariableSystem.Set({OPTION_BUFFER}, EventWindow.GetTitle)]\""),
            format!("GetVariableSystem.Get({OPTION_BUFFER})"),
            format!("\n\t\t\ton_finish = \"[GetVariableSystem.Clear({OPTION_BUFFER})]\""),
        )
    } else {
        // Age and omen have fixed choices. Wait for their visible event context.
        (String::new(), "EventWindow.GetTitle".to_owned(), String::new())
    };
    format!(
        r#"	widget = {{
		name = "eu5_api_dialog_{widget}"
		size = {{ 0 0 }}
		alwaystransparent = yes
		state = {{
			name = eu5_api_show_event
			trigger_when = "[ShouldShowMessages]"
			duration = 0.2{prepare}
			on_finish = "[GetVariableSystem.Set(Concatenate('eu5_api_popup_title_{window}_', EventWindow.GetEventKey), {title})]"
			on_finish = "[GetScriptedGui('eu5_api_log_dialog_{window}').Execute({EVENT_SCOPE}.End)]"{clear}
		}}
	}}
"#
    )
}

fn inject_auto_event_state(vanilla: &str) -> anyhow::Result<String> {
    let mut out = vanilla.to_string();
    let snippet = |suffix: &str, window: &str| {
        // Let the observer collect the option grid before closing the event.
        // Capture this particular window at dispatch, not the last popup in the UI.
        format!(
            "\teu5_api_event_cmd = {{}}\n\
\tstate = {{\n\
\t\tname = eu5_api_auto_select_event_{suffix}\n\
\t\ttrigger_when = \"[And(ShouldShowMessages, GetGlobalVariable('eu5_api_auto_event').IsSet)]\"\n\
\t\tduration = 0.5\n\
\t\ton_finish = \"[GetVariableSystem.Set(Concatenate('eu5_api_auto_title_', EventWindow.GetEventKey), EventWindow.GetTitle)]\"\n\
\t\ton_finish = \"[GetScriptedGui('eu5_api_log_auto_event').Execute({EVENT_SCOPE}.AddScope('eu5_evt_window', MakeScopeFlag('{window}')).End)]\"\n\
\t\ton_finish = \"[EventWindow.SelectDefaultOption]\"\n\
\t}}\n"
        )
    };
    let targets = [
        ("name = \"event_window\"", "std", "standard"),
        ("name = \"expeditions_event_window\"", "exp", "expedition"),
        ("type AgeEventWindow = window {", "age", "age"),
        ("type OmensEventWindow = window {", "omen", "omen"),
    ];
    let mut matched = false;
    for (anchor, suffix, window) in targets {
        if out.contains(anchor) {
            matched = true;
            let marker = format!("eu5_api_auto_select_event_{suffix}");
            out = inject_line_after(&out, &marker, anchor, &snippet(suffix, window))?;
            let marker = format!("eu5_api_dialog_{window}");
            out = inject_line_after(&out, &marker, anchor, &dialog_observer(window, window))?;
        }
    }
    if !matched {
        anyhow::bail!("Could not locate any event window anchor in eventwindow.gui");
    }
    for template in ["event_option_entry", "expedition_event_option_entry"] {
        let marker = format!("eu5_api_capture_{template}");
        if out.contains(&marker) {
            continue;
        }
        let normalized = out.replace("\r\n", "\n");
        let anchor = format!("template {template} {{\n\tcontainer = {{");
        if normalized.contains(&anchor) {
            out = inject_line_after(&normalized, &marker, &anchor, &option_observer(template))?;
        }
    }
    Ok(out)
}

fn inject_auto_message_state(vanilla: &str) -> anyhow::Result<String> {
    let anchor = "name = \"basic_message_template\"";
    let mut out = inject_line_after(
        vanilla,
        "eu5_api_auto_accept_msg",
        anchor,
        "\teu5_api_msg_cmd = {}\n\
\tstate = {\n\
\t\tname = eu5_api_auto_accept_msg\n\
\t\ttrigger_when = \"[GetGlobalVariable('eu5_api_auto_event').IsSet]\"\n\
\t\tduration = 0.2\n\
\t\ton_finish = \"[MessagePopup.OnAccept]\"\n\
\t}\n",
    )?;
    let observer = dialog_observer("message", "message");
    out = inject_line_after(&out, "eu5_api_dialog_message", anchor, &observer)?;
    // This popup is a standalone window in EU5 1.4.10. It does not inherit
    // message_template. Add only the observer and an idle manual command slot.
    let expedition = "name = \"expedition_message_popup\"";
    if out.contains(expedition) {
        let observer = dialog_observer("expedition_message", "message");
        let extra = format!("{observer}\teu5_api_msg_cmd = {{}}\n");
        out = inject_line_after(&out, "eu5_api_dialog_expedition_message", expedition, &extra)?;
    }
    Ok(out)
}

fn register_mod_in_playsets(playsets_path: &Path, mod_dir: &Path) -> anyhow::Result<()> {
    let raw = fs::read_to_string(playsets_path)?;
    let mut json: serde_json::Value = serde_json::from_str(&raw)?;
    let dir_no_slash = mod_dir.to_string_lossy().replace('\\', "/").trim_end_matches('/').to_string();
    let dir_with_slash = format!("{dir_no_slash}/");
    let playsets = json
        .get_mut("playsets")
        .and_then(|v| v.as_array_mut())
        .ok_or_else(|| anyhow::anyhow!("playsets.json missing `playsets` array"))?;
    let active = playsets
        .iter_mut()
        .find(|ps| ps.get("isActive").and_then(|v| v.as_bool()) == Some(true))
        .ok_or_else(|| anyhow::anyhow!("No active playset found in playsets.json"))?;
    if let Some(arr) = active
        .get_mut("orderedListMods")
        .and_then(|v| v.as_array_mut())
    {
        arr.retain(|m| {
            let p_norm = m
                .get("path")
                .and_then(|v| v.as_str())
                .map(|s| s.replace('\\', "/").trim_end_matches('/').to_string());
            let d_norm = m
                .get("dir")
                .and_then(|v| v.as_str())
                .map(|s| s.replace('\\', "/").trim_end_matches('/').to_string());
            m.get("id").and_then(|v| v.as_str()) != Some("eu5_native_api_bridge")
                && m.get("displayName").and_then(|v| v.as_str()) != Some("EU5 Native API Bridge")
                && p_norm.as_deref() != Some(dir_no_slash.as_str())
                && d_norm.as_deref() != Some(dir_no_slash.as_str())
        });
        let pos = arr.len();
        // Match EU5 1.4.10 native playsets.json schema (isEnabled + trailing slash)
        arr.push(serde_json::json!({
            "displayName": "EU5 Native API Bridge",
            "id": "eu5_native_api_bridge",
            "isEnabled": true,
            "position": pos,
            "steamId": "",
            "version": "0.4.0",
            "path": dir_with_slash
        }));
    }
    fs::write(playsets_path, serde_json::to_string_pretty(&json)?)?;
    Ok(())
}

fn run_mod_install(cfg: &AppConfig, template_dir: &Path) -> anyhow::Result<String> {
    let Some(dest) = cfg.resolved_bridge_mod_dir() else {
        anyhow::bail!("Could not resolve bridge_mod_dir");
    };
    let Some(udir) = cfg.resolved_user_data_dir() else {
        anyhow::bail!("Could not resolve user_data_dir");
    };
    let Some(idir) = cfg.resolved_install_dir() else {
        anyhow::bail!("Could not resolve EU5 install_dir");
    };
    install_mod_files(template_dir, &dest)?;

    // Patch-exact single-line injection into vanilla ingame_topbar.gui
    let vanilla_topbar = idir
        .join("game")
        .join("in_game")
        .join("gui")
        .join("ingame_topbar.gui");
    let tb_text = fs::read_to_string(&vanilla_topbar)?;
    let patched = inject_dispatch_slot(&tb_text)?;
    let dest_topbar = dest.join("in_game").join("gui").join("ingame_topbar.gui");
    if let Some(p) = dest_topbar.parent() {
        fs::create_dir_all(p)?;
    }
    fs::write(&dest_topbar, patched.as_bytes())?;

    // Optional single-state injection into eventwindow.gui for unattended auto-event selection
    let vanilla_ew = idir
        .join("game")
        .join("in_game")
        .join("gui")
        .join("eventwindow.gui");
    if vanilla_ew.exists() {
        let ew_text = fs::read_to_string(&vanilla_ew)?;
        let patched_ew = inject_auto_event_state(&ew_text)?;
        let dest_ew = dest.join("in_game").join("gui").join("eventwindow.gui");
        fs::write(&dest_ew, patched_ew.as_bytes())?;
    }

    // Optional single-state injection into messages.gui for unattended MessagePopup auto-accept
    let vanilla_msg = idir
        .join("game")
        .join("in_game")
        .join("gui")
        .join("messages.gui");
    if vanilla_msg.exists() {
        let msg_text = fs::read_to_string(&vanilla_msg)?;
        let patched_msg = inject_auto_message_state(&msg_text)?;
        let dest_msg = dest.join("in_game").join("gui").join("messages.gui");
        fs::write(&dest_msg, patched_msg.as_bytes())?;
    }

    // Optional v3.3 frontend mainmenu slot injection (zero-click Continue / Load / New Game / Quit)
    let vanilla_mm = idir
        .join("game")
        .join("main_menu")
        .join("gui")
        .join("frontend_mainview.gui");
    if vanilla_mm.exists() {
        let mm_text = fs::read_to_string(&vanilla_mm)?;
        let patched_mm = inject_line_after(
            &mm_text,
            "eu5_api_mainmenu_slot",
            "name = \"mainmenu_panel\"",
            "\teu5_api_mainmenu_slot = {}\n",
        )?;
        let dest_mm = dest.join("main_menu").join("gui").join("frontend_mainview.gui");
        if let Some(p) = dest_mm.parent() {
            fs::create_dir_all(p)?;
        }
        fs::write(&dest_mm, patched_mm.as_bytes())?;
    }

    // Optional v3.3 singleplayer slot injection (zero-click ToCountrySelect)
    let vanilla_sp = idir
        .join("game")
        .join("main_menu")
        .join("gui")
        .join("frontend_singleplayer.gui");
    if vanilla_sp.exists() {
        let sp_text = fs::read_to_string(&vanilla_sp)?;
        let patched_sp = inject_line_after(
            &sp_text,
            "eu5_api_singleplayer_slot",
            "name = \"mainmenu_single_player\"",
            "\teu5_api_singleplayer_slot = {}\n",
        )?;
        let dest_sp = dest.join("main_menu").join("gui").join("frontend_singleplayer.gui");
        if let Some(p) = dest_sp.parent() {
            fs::create_dir_all(p)?;
        }
        fs::write(&dest_sp, patched_sp.as_bytes())?;
    }

    // Optional v3.3 lobby slot injection (zero-click SetLobbyCountryTag / StartLobbyGame)
    let vanilla_lobby = idir
        .join("game")
        .join("in_game")
        .join("gui")
        .join("multiplayer_lobby.gui");
    if vanilla_lobby.exists() {
        let lb_text = fs::read_to_string(&vanilla_lobby)?;
        let patched_lb = inject_line_after(
            &lb_text,
            "eu5_api_lobby_slot",
            "blockoverride \"left_panel_content\" {",
            "\t\teu5_api_lobby_slot = {}\n",
        )?;
        let dest_lb = dest.join("in_game").join("gui").join("multiplayer_lobby.gui");
        fs::write(&dest_lb, patched_lb.as_bytes())?;
    }

    // Optional v4.0 peace_offer_view.gui slot injection (suggest/send peace treaties)
    let vanilla_peace = idir
        .join("game")
        .join("in_game")
        .join("gui")
        .join("peace_offer_view.gui");
    if vanilla_peace.exists() {
        let p_text = fs::read_to_string(&vanilla_peace)?;
        let patched_p = inject_line_after(
            &p_text,
            "eu5_api_peace_cmd",
            "name = \"peace_offer_view\"",
            "\teu5_api_peace_cmd = {}\n",
        )?;
        let dest_p = dest.join("in_game").join("gui").join("peace_offer_view.gui");
        fs::write(&dest_p, patched_p.as_bytes())?;
    }

    // Create run/eu5_api_boot.txt and valid silent eu5_api_poll.txt (UTF-8 BOM)
    let run_dir = udir.join("run");
    fs::create_dir_all(&run_dir)?;
    let boot_script = "\u{FEFF}# eu5-api v4.0 boot telemetry\n\
test_log = { name = eu5_api text = \"@@EU5API_EVT:{\\\"event\\\":\\\"gui_boot\\\",\\\"ok\\\":true,\\\"protocol\\\":\\\"v4.0\\\"}\" }\n";
    fs::write(run_dir.join("eu5_api_boot.txt"), boot_script.as_bytes())?;
    let poll_path = run_dir.join("eu5_api_poll.txt");
    if !poll_path.exists() || fs::metadata(&poll_path).map(|m| m.len()).unwrap_or(0) <= 3 {
        fs::write(&poll_path, IDLE_POLL_SCRIPT.as_bytes())?;
    }

    // Back up playsets.json once and register eu5-bridge-mod in active playset
    let playsets_path = udir.join("playsets.json");
    let backup_path = udir.join("playsets.json.eu5api.bak");
    if playsets_path.exists() {
        if !backup_path.exists() {
            fs::copy(&playsets_path, &backup_path)?;
        }
        register_mod_in_playsets(&playsets_path, &dest)?;
    }

    Ok(format!(
        "Installed invisible EU5 bridge mod to {}\nPatched ingame_topbar.gui (1 line: eu5_api_dispatch_slot = {{}})\nCreated {}\nUpdated playsets.json (backup: {})",
        dest.display(),
        run_dir.join("eu5_api_boot.txt").display(),
        backup_path.display()
    ))
}

fn run_mod_uninstall(cfg: &AppConfig) -> anyhow::Result<String> {
    let Some(udir) = cfg.resolved_user_data_dir() else {
        anyhow::bail!("Could not resolve user_data_dir");
    };
    let mut lines = Vec::new();
    let playsets_path = udir.join("playsets.json");
    let backup_path = udir.join("playsets.json.eu5api.bak");
    if backup_path.exists() {
        fs::copy(&backup_path, &playsets_path)?;
        lines.push(format!("Restored playsets.json from {}", backup_path.display()));
    }
    if let Some(dest) = cfg.resolved_bridge_mod_dir() {
        if dest.exists() {
            fs::remove_dir_all(&dest)?;
            lines.push(format!("Removed {}", dest.display()));
        }
    }
    Ok(lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mod_lifecycle_isolated_install_idempotent_and_uninstall() {
        let tmp = std::env::temp_dir().join(format!(
            "eu5_mod_lifecycle_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = fs::remove_dir_all(&tmp);
        let fake_install = tmp.join("fake_install");
        let fake_user = tmp.join("fake_user_data");
        let mod_dest = fake_user.join("mod").join("eu5-bridge-mod");
        let topbar_dir = fake_install.join("game").join("in_game").join("gui");
        fs::create_dir_all(&topbar_dir).unwrap();
        fs::create_dir_all(&fake_user).unwrap();
        fs::write(
            topbar_dir.join("ingame_topbar.gui"),
            "widget = {\n\tname = \"ingame_topbar\"\n\t# existing\n}\n",
        )
        .unwrap();
        fs::write(topbar_dir.join("eventwindow.gui"), concat!(
            "window = {\n\tname = \"event_window\"\n}\n",
            "window = {\n\tname = \"expeditions_event_window\"\n}\n",
            "type AgeEventWindow = window {\n}\n",
            "type OmensEventWindow = window {\n}\n",
            "template event_option_entry {\r\n\tcontainer = {\r\n\t}\r\n}\r\n",
            "template expedition_event_option_entry {\n\tcontainer = {\n\t}\n}\n",
        )).unwrap();
        fs::write(topbar_dir.join("messages.gui"), concat!(
            "template message_template {\n\tname = \"basic_message_template\"\n}\n",
            "window = {\n\tname = \"expedition_message_popup\"\n}\n",
        )).unwrap();

        let original_playsets = serde_json::json!({
            "playsets": [
                {
                    "name": "Active",
                    "isActive": true,
                    "orderedListMods": [
                        { "id": "other_mod", "displayName": "Other", "enabled": true, "position": 0, "path": "C:/mods/other" }
                    ]
                },
                {
                    "name": "Inactive",
                    "isActive": false,
                    "orderedListMods": [
                        { "id": "keep_me", "displayName": "Keep", "enabled": false, "position": 0, "path": "C:/mods/keep" }
                    ]
                }
            ]
        });
        let original_bytes = serde_json::to_string_pretty(&original_playsets).unwrap();
        let playsets_path = fake_user.join("playsets.json");
        fs::write(&playsets_path, original_bytes.as_bytes()).unwrap();

        let template_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("mod")
            .join("eu5-bridge-mod");

        let cfg = AppConfig {
            install_dir: Some(fake_install),
            user_data_dir: Some(fake_user.clone()),
            data_dir: tmp.join("data"),
            bridge_mod_dir: Some(mod_dest.clone()),
            ..AppConfig::default()
        };

        // 0. Initially not installed
        assert!(!bridge_status(Some(&fake_user), Some(&mod_dest)).mod_installed);

        // 1. First install
        run_mod_install(&cfg, &template_dir).unwrap();
        assert!(bridge_status(Some(&fake_user), Some(&mod_dest)).mod_installed);
        assert!(mod_dest.join(".metadata").join("metadata.json").exists());
        let hooks = mod_dest.join(EVENT_HOOK_PATH);
        assert_eq!(fs::read(&hooks).unwrap(), EVENT_HOOKS);
        assert!(EVENT_HOOKS.starts_with(b"\xef\xbb\xbf"));
        assert!(fs::read_to_string(&hooks).unwrap().contains("monthly_country_pulse"));
        let installed_gui = mod_dest.join("in_game/gui");
        let events = fs::read_to_string(installed_gui.join("eventwindow.gui")).unwrap();
        let messages = fs::read_to_string(installed_gui.join("messages.gui")).unwrap();
        let battle = fs::read_to_string(installed_gui.join("battle_result.gui")).unwrap();
        let scripts = fs::read_to_string(
            mod_dest.join("in_game/common/scripted_guis/eu5_api_sgui.txt"),
        ).unwrap();
        assert_eq!(inject_auto_event_state(&events).unwrap(), events);
        assert_eq!(events.matches("eu5_api_log_auto_event').Execute").count(), 4);
        let auto_gate = "trigger_when = \"[And(ShouldShowMessages, GetGlobalVariable('eu5_api_auto_event').IsSet)]\"\n\t\tduration = 0.5\n";
        assert_eq!(events.matches(auto_gate).count(), 4);
        assert!(!events.contains("'eu5_api_popup_title'"));
        assert!(!events.contains("'eu5_api_event_key'"));
        for window in ["standard", "expedition", "age", "omen"] {
            let expected = format!(
                "GetVariableSystem.Set(Concatenate('eu5_api_auto_title_', EventWindow.GetEventKey), EventWindow.GetTitle)]\"\n\
\t\ton_finish = \"[GetScriptedGui('eu5_api_log_auto_event').Execute({EVENT_SCOPE}.AddScope('eu5_evt_window', MakeScopeFlag('{window}')).End)]\"\n\
\t\ton_finish = \"[EventWindow.SelectDefaultOption]"
            );
            assert_eq!(events.matches(&expected).count(), 1);
        }
        let dispatch = scripts.split_once("eu5_api_log_auto_event = {").unwrap().1.split_once("\n}").unwrap().0;
        assert!(dispatch.contains("saved_scopes = { eu5_evt_key eu5_evt_window }"));
        assert!(dispatch.contains("@@EU5_TITLE:[GetVariableSystem.Get(Concatenate('eu5_api_auto_title_', SCOPE.GetFlagName('eu5_evt_key')))]"));
        assert!(dispatch.contains("SCOPE.GetFlagName('eu5_evt_window')"));
        assert_eq!(events.matches("@@EU5_CHOICE:").count(), 2);
        for template in ["event_option_entry", "expedition_event_option_entry"] {
            let expected = format!("template {template} {{\n\tcontainer = {{\n{}", option_observer(template));
            assert!(events.contains(&expected), "Option grid items must have exactly one child");
        }
        for key in eu5_state::watcher::DIALOG_CHOICE_KEYS {
            let probe = format!("EventOption.KeyEndWith('.{key}')");
            assert_eq!(events.matches(&probe).count(), 2);
        }
        assert_eq!(inject_auto_message_state(&messages).unwrap(), messages);
        assert_eq!(messages.matches("eu5_api_msg_cmd = {}").count(), 2);
        assert_eq!(messages.matches("MessagePopup.OnAccept").count(), 1);
        for (window, gui, target, options) in [
            ("standard", &events, "event", "default"),
            ("expedition", &events, "event", "default"),
            ("age", &events, "event", "default,adm,dip,mil"),
            ("omen", &events, "event", "default"),
            ("message", &messages, "message", "accept"),
            ("battle", &battle, "message", "accept"),
        ] {
            let observer = dialog_observer(window, window);
            assert_eq!(gui.replace("\r\n", "\n").matches(&observer).count(), 1);
            assert!(!observer.contains("auto_event"));
            assert!(!observer.contains("SelectDefaultOption"));
            assert!(!observer.contains("OnAccept"));
            let notify = observer.find(&format!("GetScriptedGui('eu5_api_log_dialog_{window}')")).unwrap();
            let title_slot = if target == "event" {
                format!("eu5_api_popup_title_{window}")
            } else {
                "eu5_api_popup_title".to_owned()
            };
            if target == "event" {
                assert!(observer.contains("trigger_when = \"[ShouldShowMessages]\"\n\t\t\tduration = 0.2\n"));
                assert!(!observer.contains("trigger_on_create"));
                let source = if matches!(window, "standard" | "expedition") {
                    let prepare = format!("on_start = \"[GetVariableSystem.Set({OPTION_BUFFER}, EventWindow.GetTitle)");
                    let clear = format!("on_finish = \"[GetVariableSystem.Clear({OPTION_BUFFER})");
                    assert!(observer.find(&prepare).unwrap() < notify);
                    assert!(observer.find(&clear).unwrap() > notify);
                    format!("GetVariableSystem.Get({OPTION_BUFFER})")
                } else {
                    assert!(!observer.contains(OPTION_BUFFER));
                    "EventWindow.GetTitle".to_owned()
                };
                let set_title = format!("on_finish = \"[GetVariableSystem.Set(Concatenate('{title_slot}_', EventWindow.GetEventKey), {source})");
                assert!(observer.find(&set_title).unwrap() < notify);
                assert!(observer[notify..].contains(&format!(".Execute({EVENT_SCOPE}.End)")));
                assert!(observer.contains("on_finish = \"[GetScriptedGui("));
            } else {
                let set_title = "on_start = \"[GetVariableSystem.Set('eu5_api_popup_title', MessagePopup.GetTitle)";
                assert!(observer.find(set_title).unwrap() < notify);
                assert!(!observer.contains("eu5_api_event_key"));
            }
            let key = format!("eu5_api_log_dialog_{window} = {{");
            let body = scripts.split_once(&key).unwrap().1.split_once("\n}").unwrap().0;
            assert!(!body.contains("global_variable"));
            let text = body.split_once("@@EU5API_EVT:").unwrap().1.split_once("\" }").unwrap().0;
            let text = text.replace("\\\"", "\"").replace("[GetCurrentYear]", "1400");
            let (json, title) = text.split_once("@@EU5_TITLE:").unwrap();
            let payload: serde_json::Value = serde_json::from_str(json).unwrap();
            if target == "event" {
                assert!(body.contains("saved_scopes = { eu5_evt_key }"));
                assert_eq!(payload["event_key"], "[SCOPE.GetFlagName('eu5_evt_key')]");
                assert_eq!(title, format!("[GetVariableSystem.Get(Concatenate('{title_slot}_', SCOPE.GetFlagName('eu5_evt_key')))]"));
            } else {
                assert_eq!(title, format!("[GetVariableSystem.Get('{title_slot}')]"));
                assert!(payload.get("event_key").is_none());
            }
            assert_eq!(payload["event"], "dialog_opened");
            assert_eq!(payload["window"], window);
            assert_eq!(payload["target"], target);
            assert_eq!(payload["options"], options);
            assert_eq!(payload["date"], "[GetDateString]");
            for option in options.split(',') {
                assert!(http::dialog_command(target, option).is_ok());
            }
        }
        assert!(messages.contains(&dialog_observer("expedition_message", "message")));
        let patched_tb = fs::read_to_string(mod_dest.join("in_game").join("gui").join("ingame_topbar.gui")).unwrap();
        assert_eq!(patched_tb.matches("eu5_api_dispatch_slot = {}").count(), 1);
        assert!(fake_user.join("run").join("eu5_api_boot.txt").exists());
        assert_eq!(fs::read(fake_user.join("run").join("eu5_api_poll.txt")).unwrap(), IDLE_POLL_SCRIPT.as_bytes());
        assert_eq!(fs::read_to_string(fake_user.join("playsets.json.eu5api.bak")).unwrap(), original_bytes);

        let ps_after: serde_json::Value = serde_json::from_str(&fs::read_to_string(&playsets_path).unwrap()).unwrap();
        let active_mods = ps_after["playsets"][0]["orderedListMods"].as_array().unwrap();
        assert_eq!(active_mods.len(), 2);
        assert_eq!(active_mods[1]["id"], "eu5_native_api_bridge");
        assert_eq!(active_mods[1]["isEnabled"], true);
        let expected_path = format!("{}/", mod_dest.to_string_lossy().replace('\\', "/").trim_end_matches('/'));
        assert_eq!(active_mods[1]["path"], expected_path);
        assert_eq!(ps_after["playsets"][1], original_playsets["playsets"][1]);

        // 2. Idempotent reinstall preserves existing poll file, backup, and single entries
        fs::write(fake_user.join("run").join("eu5_api_poll.txt"), b"\xef\xbb\xbf# custom marker\n").unwrap();
        fs::write(&hooks, b"\xef\xbb\xbf# legacy placeholder\n").unwrap();
        run_mod_install(&cfg, &template_dir).unwrap();
        assert_eq!(fs::read(&hooks).unwrap(), EVENT_HOOKS);
        fs::write(&hooks, LEGACY_HOOKS.lines().collect::<Vec<_>>().join("\r\n")).unwrap();
        run_mod_install(&cfg, &template_dir).unwrap();
        assert_eq!(fs::read(&hooks).unwrap(), EVENT_HOOKS);
        let custom = [EVENT_HOOKS, b"\n# local customization\n"].concat();
        fs::write(&hooks, &custom).unwrap();
        run_mod_install(&cfg, &template_dir).unwrap();
        assert_eq!(fs::read(&hooks).unwrap(), custom);
        let patched_tb2 = fs::read_to_string(mod_dest.join("in_game").join("gui").join("ingame_topbar.gui")).unwrap();
        assert_eq!(patched_tb2.matches("eu5_api_dispatch_slot").count(), 1);
        let ps_after2: serde_json::Value = serde_json::from_str(&fs::read_to_string(&playsets_path).unwrap()).unwrap();
        assert_eq!(ps_after2["playsets"][0]["orderedListMods"].as_array().unwrap().len(), 2);
        assert_eq!(fs::read_to_string(fake_user.join("playsets.json.eu5api.bak")).unwrap(), original_bytes);
        assert!(fs::read_to_string(fake_user.join("run").join("eu5_api_poll.txt")).unwrap().contains("custom marker"));

        // 3. Uninstall restores playsets.json byte-for-byte and removes mod dir
        run_mod_uninstall(&cfg).unwrap();
        assert!(!bridge_status(Some(&fake_user), Some(&mod_dest)).mod_installed);
        assert!(!mod_dest.exists());
        assert_eq!(fs::read_to_string(&playsets_path).unwrap(), original_bytes);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn mod_helpers_reject_missing_anchor_and_no_active_playset() {
        assert!(inject_dispatch_slot("widget = { name = \"other\" }").is_err());

        let tmp = std::env::temp_dir().join(format!("eu5_mod_err_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let ps_path = tmp.join("playsets.json");
        fs::write(
            &ps_path,
            serde_json::json!({ "playsets": [{ "name": "Idle", "isActive": false, "orderedListMods": [] }] }).to_string(),
        )
        .unwrap();
        assert!(register_mod_in_playsets(&ps_path, &tmp.join("mod")).is_err());
        let _ = fs::remove_dir_all(&tmp);
    }
}
