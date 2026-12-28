// Render del dashboard con ratatui.
use std::time::Instant;

use ratatui::{
    layout::{Alignment, Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Cell, Clear, Paragraph, Row, Table, TableState, Wrap},
    Frame,
};

use crate::ssh::{Job, PartRow};

pub struct App {
    pub target: String,
    pub user: String,
    pub jobs: Vec<Job>,
    pub parts: Vec<PartRow>,
    pub state: TableState,
    pub mine_only: bool,
    pub paused: bool,
    pub help: bool,
    pub confirm: Option<String>,
    pub status: String,
    pub connected: bool,
    pub refresh_in_flight: bool,
    pub last_ms: Option<u128>,
    pub last_fetch: Option<Instant>,
}

impl App {
    pub fn new(target: String, user: String) -> App {
        App {
            target,
            user,
            jobs: Vec::new(),
            parts: Vec::new(),
            state: TableState::default(),
            mine_only: false,
            paused: false,
            help: false,
            confirm: None,
            status: String::from("iniciando..."),
            connected: false,
            refresh_in_flight: false,
            last_ms: None,
            last_fetch: None,
        }
    }

    /// Jobs visibles según el filtro (copia dueña para evitar préstamos).
    pub fn visible(&self) -> Vec<Job> {
        self.jobs
            .iter()
            .filter(|j| !self.mine_only || j.user == self.user)
            .cloned()
            .collect()
    }

    pub fn selected_id(&self) -> Option<String> {
        let vis = self.visible();
        vis.get(self.state.selected().unwrap_or(0))
            .map(|j| j.id.clone())
    }
}

// ------------------------------------------------------------------ estilos --

fn state_style(s: &str) -> Style {
    match s {
        "R" | "RUNNING" => Style::default()
            .fg(Color::Green)
            .add_modifier(Modifier::BOLD),
        "PD" | "PENDING" => Style::default().fg(Color::Yellow),
        "CG" | "COMPLETING" => Style::default().fg(Color::Cyan),
        "CD" | "COMPLETED" => Style::default().fg(Color::DarkGray),
        "CA" | "CANCELLED" => Style::default().fg(Color::Red),
        "F" | "FAILED" => Style::default()
            .fg(Color::Red)
            .add_modifier(Modifier::BOLD),
        "S" | "SUSPENDED" => Style::default().fg(Color::Magenta),
        _ => Style::default(),
    }
}

/// Estado en forma corta para la columna ST.
fn state_short(s: &str) -> &str {
    match s {
        "RUNNING" => "RUN",
        "PENDING" => "PEND",
        "COMPLETING" => "COMPL",
        "COMPLETED" => "DONE",
        "CANCELLED" => "CANCEL",
        "FAILED" => "FAIL",
        "SUSPENDED" => "SUSP",
        "PREEMPTED" => "PREEM",
        _ => s,
    }
}

fn node_style(s: &str) -> Style {
    match s {
        "idle" => Style::default().fg(Color::Green),
        "mix" => Style::default().fg(Color::Cyan),
        "alloc" | "allocated" => Style::default().fg(Color::Yellow),
        "drain" | "drained" | "drng" => Style::default().fg(Color::Red),
        "down" | "fail" => Style::default()
            .fg(Color::Red)
            .add_modifier(Modifier::BOLD),
        _ => Style::default(),
    }
}

// -------------------------------------------------------------------- draw --

pub fn draw(f: &mut Frame, app: &mut App) {
    let area = f.area();
    let [header, main, parts_area, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(5),
        Constraint::Length(8),
        Constraint::Length(1),
    ])
    .areas(area);

    draw_header(f, app, header);
    draw_jobs(f, app, main);
    draw_partitions(f, app, parts_area);
    draw_footer(f, app, footer);

    if app.help {
        draw_help(f, area);
    }
    if let Some(id) = app.confirm.clone() {
        draw_confirm(f, area, &id);
    }
}

fn draw_header(f: &mut Frame, app: &App, area: Rect) {
    let total = app.jobs.len();
    let n_running = app.jobs.iter().filter(|j| j.state.starts_with('R')).count();
    let n_pending = app.jobs.iter().filter(|j| j.state.starts_with('P')).count();
    let age = app
        .last_fetch
        .map(|t| format!("actualizado hace {}s", t.elapsed().as_secs()))
        .unwrap_or_else(|| "sin datos".to_string());

    let conn = if app.connected {
        Span::styled("● ", Style::default().fg(Color::Green))
    } else {
        Span::styled("○ ", Style::default().fg(Color::Red))
    };

    let spans = vec![
        Span::styled(
            " tokiorush ",
            Style::default()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(format!(" {} ", app.target)),
        conn,
        Span::raw(format!("jobs:{total} ")),
        Span::styled(format!("R:{n_running} "), Style::default().fg(Color::Green)),
        Span::styled(format!("PD:{n_pending} "), Style::default().fg(Color::Yellow)),
        Span::styled(
            if app.paused { "PAUSA" } else { "AUTO" },
            Style::default()
                .fg(if app.paused { Color::Yellow } else { Color::DarkGray })
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(format!(" | {age} | ")),
        Span::styled(app.status.as_str(), Style::default().fg(Color::DarkGray)),
    ];
    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn draw_jobs(f: &mut Frame, app: &mut App, area: Rect) {
    let vis = app.visible();
    let rows: Vec<Row> = vis
        .iter()
        .map(|j| {
            let last_col = if j.reason.is_empty() {
                j.nodelist.clone()
            } else {
                j.reason.clone()
            };
            Row::new(vec![
                Cell::from(j.id.clone()),
                Cell::from(state_short(&j.state)).style(state_style(&j.state)),
                Cell::from(j.time.clone()),
                Cell::from(j.nodes.clone()),
                Cell::from(j.partition.clone()),
                Cell::from(j.name.clone()),
                Cell::from(j.user.clone()).style(if j.user == app.user {
                    Style::default()
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default()
                }),
                Cell::from(last_col),
            ])
        })
        .collect();

    let header_style = Style::default()
        .fg(Color::DarkGray)
        .add_modifier(Modifier::BOLD);
    let table = Table::new(
        rows,
        [
            Constraint::Length(8),  // JOBID
            Constraint::Length(7),  // ST
            Constraint::Length(9),  // TIME
            Constraint::Length(6),  // NODES
            Constraint::Length(11), // PARTITION
            Constraint::Length(20), // NAME
            Constraint::Length(12), // USER
            Constraint::Min(20),    // NODELIST / REASON
        ],
    )
    .header(
        Row::new(vec![
            Cell::from("JOBID"),
            Cell::from("ST"),
            Cell::from("TIME"),
            Cell::from("NODES"),
            Cell::from("PARTITION"),
            Cell::from("NAME"),
            Cell::from("USER"),
            Cell::from("NODELIST / REASON"),
        ])
        .style(header_style),
    )
    .row_highlight_style(Style::default().bg(Color::DarkGray))
    .highlight_symbol("▸ ")
    .block(
        Block::bordered().title(format!(
            " Jobs — {} ({} visibles) ",
            if app.mine_only { "solo míos" } else { "todo el cluster" },
            vis.len()
        )),
    );

    f.render_stateful_widget(table, area, &mut app.state);
}

fn draw_partitions(f: &mut Frame, app: &App, area: Rect) {
    let rows: Vec<Row> = app
        .parts
        .iter()
        .map(|p| {
            Row::new(vec![
                Cell::from(p.partition.clone()),
                Cell::from(p.avail.clone()),
                Cell::from(p.timelimit.clone()),
                Cell::from(p.nodes.clone()),
                Cell::from(p.state.clone()).style(node_style(&p.state)),
                Cell::from(p.nodelist.clone()),
            ])
        })
        .collect();

    let table = Table::new(
        rows,
        [
            Constraint::Length(12),
            Constraint::Length(6),
            Constraint::Length(10),
            Constraint::Length(6),
            Constraint::Length(8),
            Constraint::Min(20),
        ],
    )
    .header(
        Row::new(vec![
            Cell::from("PARTITION"),
            Cell::from("AVAIL"),
            Cell::from("TIMELIMIT"),
            Cell::from("NODES"),
            Cell::from("STATE"),
            Cell::from("NODELIST"),
        ])
        .style(
            Style::default()
                .fg(Color::DarkGray)
                .add_modifier(Modifier::BOLD),
        ),
    )
    .block(Block::bordered().title(" Particiones — sinfo "));

    f.render_widget(table, area);
}

fn draw_footer(f: &mut Frame, app: &App, area: Rect) {
    let hints = if app.confirm.is_some() {
        " y = cancelar · n = descartar ".to_string()
    } else {
        " q salir · ↑↓/jk navegar · r refrescar · p pausa · u solo-míos · n smoke-job · c cancelar · ? ayuda "
            .to_string()
    };
    let line = Line::from(vec![
        Span::styled(hints, Style::default().fg(Color::DarkGray)),
        Span::raw(format!("  {}", app.status)),
    ]);
    f.render_widget(Paragraph::new(line), area);
}

fn centered(width_pct: u16, height: u16, area: Rect) -> Rect {
    let w = area.width * width_pct / 100;
    let x = area.x + (area.width - w) / 2;
    let y = area.y + (area.height - height) / 2;
    Rect {
        x,
        y,
        width: w,
        height,
    }
}

fn draw_help(f: &mut Frame, area: Rect) {
    let popup = centered(60, 14, area);
    f.render_widget(Clear, popup);
    let text = vec![
        Line::from("tokiorush — dashboard SLURM vía russh + ratatui"),
        Line::from(""),
        Line::from("↑ / ↓ / j / k    navegar la tabla de jobs"),
        Line::from("r               refrescar ahora"),
        Line::from("p               pausar / reanudar auto-refresh"),
        Line::from("u               alternar 'solo mis jobs'"),
        Line::from("n               lanzar smoke-job (sleep 60s)"),
        Line::from("c               cancelar job seleccionado (pide confirmación)"),
        Line::from("?               mostrar / ocultar esta ayuda"),
        Line::from("Esc / ?         cerrar esta ayuda"),
        Line::from("q               salir"),
    ];
    f.render_widget(
        Paragraph::new(text)
            .wrap(Wrap { trim: false })
            .alignment(Alignment::Left)
            .block(Block::bordered().title(" ayuda ")),
        popup,
    );
}

fn draw_confirm(f: &mut Frame, area: Rect, id: &str) {
    let popup = centered(50, 5, area);
    f.render_widget(Clear, popup);
    let text = vec![
        Line::from(format!("¿Cancelar el job {id}?")),
        Line::from(""),
        Line::from("y = sí (scancel)   ·   n / Esc = descartar"),
    ];
    f.render_widget(
        Paragraph::new(text)
            .alignment(Alignment::Center)
            .block(
                Block::bordered()
                    .title(" confirmación ")
                    .style(Style::default().fg(Color::Yellow)),
            ),
        popup,
    );
}