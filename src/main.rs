// tokiorush — dashboard de jobs SLURM vía SSH (russh + tokio + ratatui).
//
// Uso: tokiorush <usuario@host[:puerto]> [ruta-clave]
mod ssh;
mod ui;

use std::io;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use crossterm::{
    execute,
    event::{Event, KeyCode, KeyEvent, KeyEventKind},
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use ratatui::{Terminal, backend::CrosstermBackend};
use tokio::sync::mpsc;

use ssh::{Cmd, ConnCfg, UiMsg, Worker};
use ui::{App, draw};

const REFRESH_EVERY: Duration = Duration::from_secs(3);
const POLL_MS: u64 = 150;
const DEFAULT_KEY: &str = "~/.ssh/id_ed25519";

const USAGE: &str = "\
tokiorush — dashboard de jobs SLURM vía SSH (russh + tokio + ratatui)

uso: tokiorush <usuario@host[:puerto]> [ruta-clave]

  <usuario@host[:puerto]>  destino SSH del cluster SLURM (obligatorio)
  [ruta-clave]             clave privada a usar (default: ~/.ssh/id_ed25519)

ejemplos:
  tokiorush alice@mi-cluster.universidad.edu
  tokiorush bob@hpc.example.org:2222 ~/.ssh/id_rsa
";

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        eprint!("{USAGE}");
        std::process::exit(2);
    }
    if args[0] == "-h" || args[0] == "--help" {
        print!("{USAGE}");
        std::process::exit(0);
    }

    let target = &args[0];
    let key = args.get(1).cloned().unwrap_or_else(|| DEFAULT_KEY.into());

    let cfg = parse_target(&target).with_context(|| format!("target '{target}'"))?;
    let cfg = ConnCfg {
        host: cfg.1,
        port: cfg.2,
        user: cfg.0,
        key: expand_tilde(&key),
    };

    // ---- terminal --------------------------------------------------------
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;

    // si hay panic, restaurar la terminal antes de propagar
    let original_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = disable_raw_mode();
        let _ = execute!(io::stdout(), LeaveAlternateScreen);
        original_hook(info);
    }));

    let mut terminal = Terminal::new(CrosstermBackend::new(io::stdout()))?;
    terminal.clear()?;

    // ---- canales UI <-> worker SSH ---------------------------------------
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let (ui_tx, mut ui_rx) = mpsc::unbounded_channel();
    tokio::spawn(Worker::new(cfg.clone(), ui_tx).run(cmd_rx));

    let mut app = App::new(cfg.target(), cfg.user.clone());
    let mut last_refresh = Instant::now();
    let _ = cmd_tx.send(Cmd::Refresh);

    // ---- loop principal ----------------------------------------------------
    let mut quit = false;
    while !quit {
        terminal.draw(|f| draw(f, &mut app))?;

        if crossterm::event::poll(Duration::from_millis(POLL_MS))? {
            if let Event::Key(key) = crossterm::event::read()? {
                if key.kind == KeyEventKind::Press {
                    quit = handle_key(key, &mut app, &cmd_tx, &mut last_refresh);
                }
            }
        }

        while let Ok(msg) = ui_rx.try_recv() {
            match msg {
                UiMsg::Status(s) => app.status = s,
                UiMsg::Error(e) => {
                    app.connected = false;
                    app.refresh_in_flight = false;
                    app.status = e;
                }
                UiMsg::Data(snap) => {
                    app.connected = true;
                    app.refresh_in_flight = false;
                    app.jobs = snap.jobs;
                    app.parts = snap.parts;
                    app.last_ms = Some(snap.ms);
                    app.last_fetch = Some(snap.fetched_at);
                    clamp_selection(&mut app);
                }
            }
        }

        if !app.paused
            && !app.help
            && app.confirm.is_none()
            && !app.refresh_in_flight
            && last_refresh.elapsed() >= REFRESH_EVERY
        {
            last_refresh = Instant::now();
            app.refresh_in_flight = true;
            let _ = cmd_tx.send(Cmd::Refresh);
        }
    }

    disable_raw_mode()?;
    execute!(io::stdout(), LeaveAlternateScreen)?;
    let _ = cmd_tx.send(Cmd::Quit);
    Ok(())
}

// ------------------------------------------------------------------ teclas --

/// Regresa true si la app debe salir.
fn handle_key(
    key: KeyEvent,
    app: &mut App,
    cmd_tx: &mpsc::UnboundedSender<Cmd>,
    last_refresh: &mut Instant,
) -> bool {
    // diálogo de confirmación primero
    if app.confirm.is_some() {
        match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') => {
                if let Some(id) = app.confirm.take() {
                    app.status = format!("cancelando {id}...");
                    let _ = cmd_tx.send(Cmd::Cancel(id));
                }
            }
            KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => app.confirm = None,
            _ => {}
        }
        return false;
    }

    if app.help {
        match key.code {
            KeyCode::Esc | KeyCode::Char('?') => app.help = false,
            KeyCode::Char('q') => return true,
            _ => {}
        }
        return false;
    }

    match key.code {
        KeyCode::Char('q') | KeyCode::Esc => return true,
        KeyCode::Down | KeyCode::Char('j') => {
            let n = app.visible().len();
            if n > 0 {
                let i = app.state.selected().unwrap_or(0).min(n - 1);
                app.state.select(Some((i + 1).min(n - 1)));
            }
        }
        KeyCode::Up | KeyCode::Char('k') => {
            let i = app.state.selected().unwrap_or(1);
            app.state.select(Some(i.saturating_sub(1)));
        }
        KeyCode::Char('r') => {
            if !app.refresh_in_flight {
                app.status = String::from("refrescando...");
                app.refresh_in_flight = true;
                *last_refresh = Instant::now();
                let _ = cmd_tx.send(Cmd::Refresh);
            }
        }
        KeyCode::Char('p') => {
            app.paused = !app.paused;
            app.status = if app.paused {
                String::from("auto-refresh en pausa")
            } else {
                String::from("auto-refresh activo")
            };
            if !app.paused && !app.refresh_in_flight {
                *last_refresh = Instant::now();
                app.refresh_in_flight = true;
                let _ = cmd_tx.send(Cmd::Refresh);
            }
        }
        KeyCode::Char('u') => {
            app.mine_only = !app.mine_only;
            clamp_selection(app);
            app.status = if app.mine_only {
                format!("filtro: solo jobs de {}", app.user)
            } else {
                String::from("filtro: todo el cluster")
            };
        }
        KeyCode::Char('n') => {
            app.status = String::from("lanzando smoke-job (sleep 60s)...");
            let _ = cmd_tx.send(Cmd::SubmitSmoke(60));
        }
        KeyCode::Char('c') => match app.selected_id() {
            Some(id) => app.confirm = Some(id),
            None => app.status = String::from("no hay job seleccionado"),
        },
        KeyCode::Char('?') => app.help = true,
        _ => {}
    }
    false
}

fn clamp_selection(app: &mut App) {
    let n = app.visible().len();
    if n == 0 {
        app.state.select(None);
    } else {
        let i = app.state.selected().unwrap_or(0).min(n - 1);
        app.state.select(Some(i));
    }
}

// ------------------------------------------------------------------ helpers --

fn parse_target(s: &str) -> Result<(String, String, u16)> {
    let (user, rest) = s
        .split_once('@')
        .with_context(|| "formato esperado: usuario@host[:puerto]")?;
    if user.is_empty() {
        bail!("usuario vacío");
    }
    let (host, port) = match rest.split_once(':') {
        Some((h, p)) => (
            h.to_string(),
            p.parse::<u16>().with_context(|| format!("puerto inválido: {p}"))?,
        ),
        None => (rest.to_string(), 22),
    };
    if host.is_empty() {
        bail!("host vacío");
    }
    Ok((user.to_string(), host, port))
}

fn expand_tilde(p: &str) -> String {
    if p == "~" {
        std::env::var("HOME").unwrap_or_else(|_| ".".into())
    } else if let Some(rest) = p.strip_prefix("~/") {
        format!("{}/{}", std::env::var("HOME").unwrap_or_default(), rest)
    } else {
        p.to_string()
    }
}