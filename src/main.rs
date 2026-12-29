// tokiorush v0.2 — dashboard de jobs SLURM con GUI (Slint) y SSH puro (russh).
//
// Uso: tokiorush [usuario@host[:puerto]] [ruta-clave]
// (los campos también se pueden llenar desde la ventana)
mod ssh;
mod vpn;

slint::include_modules!();

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use ssh::{Cmd, ConnCfg, Job, UiMsg, Worker};
use vpn::VpnManager;

const REFRESH_EVERY: Duration = Duration::from_secs(3);
const TIMER_MS: u64 = 250;
const DEFAULT_KEY: &str = "~/.ssh/id_ed25519";
const CONFIRM_SECS: u64 = 5;

/// Estado compartido entre los callbacks y el timer de la GUI (todo corre
/// en el hilo de la UI, por eso Rc/RefCell es suficiente).
struct View {
    all_jobs: Vec<Job>,
    visible_ids: Vec<String>,
    user: String,
    mine_only: bool,
    filter: String,
    connected: bool,
    selected: Option<usize>,
    pending_cancel: Option<(String, Instant)>,
    last_fetch: Option<Instant>,
    next_refresh: Instant,
    auto: bool,
    tick: u32,
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let prefill_addr = args.first().cloned().unwrap_or_default();
    let prefill_key = args
        .get(1)
        .cloned()
        .unwrap_or_else(|| DEFAULT_KEY.into());

    // ---- canales UI <-> worker SSH (std: el worker vive en otro hilo) -----
    let (cmd_tx, cmd_rx) = mpsc::channel::<Cmd>();
    let (ui_tx, ui_rx) = mpsc::channel::<UiMsg>();

    std::thread::Builder::new()
        .name("worker-ssh".into())
        .spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .expect("runtime tokio");
            rt.block_on(Worker::new(ui_tx).run(cmd_rx));
        })?;

    // ---------------------------------------------------------------- GUI --
    let ui = AppWindow::new()?;
    ui.set_address_input(slint::SharedString::from(prefill_addr));
    ui.set_key_input(slint::SharedString::from(prefill_key));

    let vpn = Rc::new(RefCell::new(VpnManager::new()));
    let view = Rc::new(RefCell::new(View {
        all_jobs: Vec::new(),
        visible_ids: Vec::new(),
        user: String::new(),
        mine_only: false,
        filter: String::new(),
        connected: false,
        selected: None,
        pending_cancel: None,
        last_fetch: None,
        next_refresh: Instant::now(),
        auto: true,
        tick: 0,
    }));

    // ---- callbacks de la GUI ---------------------------------------------
    // cada bloque clona el handle dos veces: uno para el receptor del
    // callback y otro para moverlo dentro del closure
    {
        let ui = ui.clone_strong();
        let ui_cb = ui.clone_strong();
        let vpn = vpn.clone();
        ui.on_connect_vpn(move |pass| {
            let res = vpn.borrow_mut().connect(pass.as_str());
            match res {
                Ok(()) => ui_cb.set_info_text(slint::SharedString::from(
                    "VPN: lanzando openfortivpn… (el tun aparece en segundos)",
                )),
                Err(e) => ui_cb.set_info_text(slint::SharedString::from(format!("VPN: {e}"))),
            }
            ui_cb.set_vpn_pass(slint::SharedString::from("")); // el password no se queda
        });
    }
    {
        let ui = ui.clone_strong();
        let ui_cb = ui.clone_strong();
        let vpn = vpn.clone();
        ui.on_disconnect_vpn(move || {
            vpn.borrow_mut().disconnect();
            ui_cb.set_info_text(slint::SharedString::from("VPN: cerrando…"));
        });
    }
    {
        let ui = ui.clone_strong();
        let cmd_tx = cmd_tx.clone();
        let view = view.clone();
        let ui_cb = ui.clone_strong();
        ui.on_connect_cluster(move |address, key| {
            let addr = address.trim();
            if addr.is_empty() {
                ui_cb.set_info_text(slint::SharedString::from(
                    "Cluster: escribe usuario@host[:puerto]",
                ));
                return;
            }
            match parse_target(addr)
                .with_context(|| format!("target '{addr}'"))
                .and_then(|(user, host, port)| {
                    Ok(ConnCfg {
                        host,
                        port,
                        user: user.clone(),
                        key: expand_tilde(&key.trim().if_empty(DEFAULT_KEY)),
                    })
                })
            {
                Ok(cfg) => {
                    let mut v = view.borrow_mut();
                    v.user = cfg.user.clone();
                    v.connected = false;
                    v.selected = None;
                    v.all_jobs.clear();
                    v.visible_ids.clear();
                    drop(v);
                    recompute(&ui_cb, &view);
                    ui_cb.set_ssh_on(false);
                    ui_cb.set_ssh_status_text(slint::SharedString::from("conectando…"));
                    let _ = cmd_tx.send(Cmd::Connect(cfg));
                }
                Err(e) => ui_cb.set_info_text(slint::SharedString::from(format!(
                    "Cluster: {e:#}"
                ))),
            }
        });
    }
    {
        let ui = ui.clone_strong();
        let cmd_tx = cmd_tx.clone();
        let view = view.clone();
        ui.on_refresh_now(move || {
            let mut v = view.borrow_mut();
            if v.connected {
                v.next_refresh = Instant::now();
                let _ = cmd_tx.send(Cmd::Refresh);
            }
        });
    }
    {
        let ui = ui.clone_strong();
        let ui_cb = ui.clone_strong();
        let cmd_tx = cmd_tx.clone();
        ui.on_submit_smoke(move || {
            ui_cb.set_info_text(slint::SharedString::from("lanzando smoke-job (sleep 60s)…"));
            let _ = cmd_tx.send(Cmd::SubmitSmoke(60));
        });
    }
    {
        let ui = ui.clone_strong();
        let ui_cb = ui.clone_strong();
        let cmd_tx = cmd_tx.clone();
        let view = view.clone();
        ui.on_cancel_job(move |idx| {
            let id = view.borrow().visible_ids.get(idx as usize).cloned();
            let Some(id) = id else {
                ui_cb.set_info_text(slint::SharedString::from("no hay job seleccionado"));
                return;
            };
            // dos pasos: el primer clic arma la cancelación, el segundo (en
            // < CONFIRM_SECS) la ejecuta.
            let confirmed = {
                let v = view.borrow();
                matches!(&v.pending_cancel, Some((pid, t)) if *pid == id && t.elapsed().as_secs() < CONFIRM_SECS)
            };
            if confirmed {
                view.borrow_mut().pending_cancel = None;
                ui_cb.set_info_text(slint::SharedString::from(format!(
                    "cancelando job {id}…"
                )));
                let _ = cmd_tx.send(Cmd::Cancel(id));
            } else {
                view.borrow_mut().pending_cancel = Some((id.clone(), Instant::now()));
                ui_cb.set_info_text(slint::SharedString::from(format!(
                    "¿seguro? vuelve a pulsar «Cancelar selección» para cancelar {id}"
                )));
            }
        });
    }
    {
        let ui = ui.clone_strong();
        let ui_cb = ui.clone_strong();
        let view = view.clone();
        ui.on_row_clicked(move |idx| {
            let mut v = view.borrow_mut();
            v.selected = (idx >= 0).then(|| idx as usize);
            drop(v);
            ui_cb.set_selected_index(idx);
            ui_cb.set_has_selection(idx >= 0);
        });
    }

    // auto-conexión opcional: TOKIORUSH_AUTOCONNECT=1 con dirección pre-llenada
    // (útil para autostart y para pruebas de la GUI)
    let addr = ui.get_address_input();
    if std::env::var("TOKIORUSH_AUTOCONNECT").is_ok() && !addr.trim().is_empty() {
        ui.invoke_connect_cluster(addr, ui.get_key_input());
    }

    // ---- timer: drena mensajes, refresca, sondea VPN ----------------------
    {
        let ui = ui.clone_strong();
        let cmd_tx = cmd_tx.clone();
        let vpn = vpn.clone();
        let view = view.clone();
        let timer = slint::Timer::default();
        timer.start(
            slint::TimerMode::Repeated,
            Duration::from_millis(TIMER_MS),
            move || {
                let mut v = view.borrow_mut();
                v.tick += 1;

                // 1) mensajes del worker SSH
                for msg in ui_rx.try_iter() {
                    match msg {
                        UiMsg::Status(s) => {
                            ui.set_info_text(slint::SharedString::from(s));
                        }
                        UiMsg::Error(e) => {
                            v.connected = false;
                            v.selected = None;
                            ui.set_has_selection(false);
                            ui.set_selected_index(-1);
                            ui.set_ssh_on(false);
                            ui.set_ssh_status_text(slint::SharedString::from("desconectado"));
                            ui.set_info_text(slint::SharedString::from(e));
                        }
                        UiMsg::Data(snap) => {
                            v.connected = true;
                            v.last_fetch = Some(Instant::now());
                            v.all_jobs = snap.jobs;
                            if v.selected.is_some_and(|i| {
                                // la selección se conserva si sigue visible
                                v.visible_ids
                                    .get(i)
                                    .map(|id| v.all_jobs.iter().any(|j| &j.id == id))
                                    .unwrap_or(false)
                            }) {
                                // ok
                            } else {
                                v.selected = None;
                                ui.set_has_selection(false);
                                ui.set_selected_index(-1);
                            }
                            let n_run = v.all_jobs.iter().filter(|j| j.state == "RUNNING").count();
                            let n_pd = v.all_jobs.iter().filter(|j| j.state == "PENDING").count();
                            ui.set_n_jobs(v.all_jobs.len() as i32);
                            ui.set_n_running(n_run as i32);
                            ui.set_n_pending(n_pd as i32);
                            let parts: Vec<PartItem> = snap
                                .parts
                                .iter()
                                .map(|p| PartItem {
                                    partition: p.partition.clone().into(),
                                    avail: p.avail.clone().into(),
                                    timelimit: p.timelimit.clone().into(),
                                    nodes: p.nodes.clone().into(),
                                    state: p.state.clone().into(),
                                    nodelist: p.nodelist.clone().into(),
                                })
                                .collect();
                            ui.set_ssh_on(true);
                            ui.set_ssh_status_text(slint::SharedString::from("conectado"));
                            ui.set_parts(slint::ModelRc::new(slint::VecModel::from(parts)));
                            drop(v);
                            recompute(&ui, &view);
                            v = view.borrow_mut();
                        }
                    }
                }

                // 2) filtro escrito en la caja de texto (sin callback extra)
                let typed = ui.get_filter_input().to_string();
                if typed != v.filter {
                    v.filter = typed;
                    v.selected = None;
                    ui.set_has_selection(false);
                    ui.set_selected_index(-1);
                    drop(v);
                    recompute(&ui, &view);
                    v = view.borrow_mut();
                }

                // 3) checkboxes (auto / solo míos)
                let auto = ui.get_auto_on();
                if auto != v.auto {
                    v.auto = auto;
                    if auto {
                        v.next_refresh = Instant::now();
                    }
                }
                let mine = ui.get_mine_on();
                if mine != v.mine_only {
                    v.mine_only = mine;
                    v.selected = None;
                    ui.set_has_selection(false);
                    ui.set_selected_index(-1);
                    drop(v);
                    recompute(&ui, &view);
                    v = view.borrow_mut();
                }

                // 4) estado de la VPN (cada ~1s)
                if v.tick % 4 == 0 {
                    let (text, on) = vpn.borrow_mut().status();
                    ui.set_vpn_status_text(slint::SharedString::from(text));
                    ui.set_vpn_on(on);
                    let log = vpn.borrow().log_text();
                    ui.set_vpn_log(slint::SharedString::from(log));
                }

                // 5) auto-refresh
                if v.connected && v.auto && Instant::now() >= v.next_refresh {
                    v.next_refresh = Instant::now() + REFRESH_EVERY;
                    let _ = cmd_tx.send(Cmd::Refresh);
                }

                // 6) antigüedad de los datos + expirar confirmación de cancel
                if let Some(t) = v.last_fetch {
                    let secs = t.elapsed().as_secs();
                    ui.set_age_text(slint::SharedString::from(format!(
                        "actualizado hace {secs}s"
                    )));
                } else {
                    ui.set_age_text(slint::SharedString::from(""));
                }
                if let Some((_, t)) = &v.pending_cancel {
                    if t.elapsed().as_secs() >= CONFIRM_SECS {
                        v.pending_cancel = None;
                    }
                }
            },
        );
    }

    ui.show()?;
    slint::run_event_loop()?;

    // al cerrar la ventana el proceso termina y el worker se lleva puestos
    Ok(())
}

/// Recalcula la lista visible según filtros y actualiza el modelo de la GUI.
fn recompute(ui: &AppWindow, view: &Rc<RefCell<View>>) {
    let mut v = view.borrow_mut();
    let items: Vec<JobItem> = v
        .all_jobs
        .iter()
        .filter(|j| {
            if v.mine_only && !v.user.is_empty() && j.user != v.user {
                return false;
            }
            if v.filter.is_empty() {
                return true;
            }
            let f = v.filter.to_lowercase();
            j.id.to_lowercase().contains(&f)
                || j.name.to_lowercase().contains(&f)
                || j.user.to_lowercase().contains(&f)
                || j.partition.to_lowercase().contains(&f)
        })
        .map(|j| JobItem {
            id: j.id.clone().into(),
            state: j.state.clone().into(),
            time: j.time.clone().into(),
            partition: j.partition.clone().into(),
            name: j.name.clone().into(),
            user: j.user.clone().into(),
            nodes: j.nodes.clone().into(),
            nodelist: j.nodelist.clone().into(),
            reason: j.reason.clone().into(),
        })
        .collect();
    v.visible_ids = v
        .all_jobs
        .iter()
        .filter(|j| {
            if v.mine_only && !v.user.is_empty() && j.user != v.user {
                return false;
            }
            if v.filter.is_empty() {
                return true;
            }
            let f = v.filter.to_lowercase();
            j.id.to_lowercase().contains(&f)
                || j.name.to_lowercase().contains(&f)
                || j.user.to_lowercase().contains(&f)
                || j.partition.to_lowercase().contains(&f)
        })
        .map(|j| j.id.clone())
        .collect();
    let n = items.len();
    drop(v);
    // si la selección señalaba un job que ya no está visible, se limpia
    let clear = view
        .borrow()
        .selected
        .is_some_and(|sel| sel >= n);
    if clear {
        view.borrow_mut().selected = None;
        ui.set_has_selection(false);
        ui.set_selected_index(-1);
    }
    ui.set_jobs(slint::ModelRc::new(slint::VecModel::from(items)));
}

// ------------------------------------------------------------------ helpers --

trait IfEmpty {
    fn if_empty(self, default: &str) -> String;
}
impl IfEmpty for &str {
    fn if_empty(self, default: &str) -> String {
        if self.is_empty() {
            default.to_string()
        } else {
            self.to_string()
        }
    }
}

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