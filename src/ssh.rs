// Sesión SSH (russh) + worker con reconexión automática para el dashboard.
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use russh::keys::{load_secret_key, PrivateKeyWithHashAlg, PublicKeyOrCertificate};
use russh::*;

// ---------------------------------------------------------------- modelos --

#[derive(Clone, Debug)]
pub struct Job {
    pub id: String,
    pub state: String,
    pub partition: String,
    pub name: String,
    pub user: String,
    pub time: String,
    pub nodes: String,
    pub nodelist: String,
    pub reason: String,
}

#[derive(Clone, Debug)]
pub struct PartRow {
    pub partition: String,
    pub avail: String,
    pub timelimit: String,
    pub nodes: String,
    pub state: String,
    pub nodelist: String,
}

#[derive(Debug)]
pub struct Snapshot {
    pub jobs: Vec<Job>,
    pub parts: Vec<PartRow>,
    // reserva para medir latencia de muestreo en v0.3
    #[allow(dead_code)]
    pub ms: u128,
    #[allow(dead_code)]
    pub fetched_at: Instant,
}

#[derive(Clone, Debug)]
pub struct ConnCfg {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub key: String,
}

impl ConnCfg {
    pub fn target(&self) -> String {
        format!("{}@{}:{}", self.user, self.host, self.port)
    }
}

// ------------------------------------------------------------- mensajes UI --

pub enum UiMsg {
    Status(String),
    Data(Snapshot),
    Error(String),
}

pub enum Cmd {
    Refresh,
    Connect(ConnCfg),
    // desconexión/quit desde la GUI llegan por cierre de ventana; se dejan
    // por compatibilidad con el worker
    #[allow(dead_code)]
    Disconnect,
    Cancel(String),
    SubmitSmoke(u32),
    #[allow(dead_code)]
    Quit,
}

// ------------------------------------------------------- cliente SSH básico --

struct Handler;

impl client::Handler for Handler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        _server_public_key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        // dashboard interno: se confía la clave del servidor (sin TOFU)
        Ok(true)
    }
}

pub struct Ssh {
    session: client::Handle<Handler>,
}

impl Ssh {
    pub async fn connect(cfg: &ConnCfg) -> Result<Ssh> {
        let key_pair = load_secret_key(&cfg.key, None)
            .with_context(|| format!("no se puede cargar la clave {}", cfg.key))?;

        let mut config = client::Config::default();
        config.inactivity_timeout = Some(Duration::from_secs(30));
        let config = Arc::new(config);

        let mut session = client::connect(config, (cfg.host.as_str(), cfg.port), Handler)
            .await
            .context("fallo TCP + handshake SSH")?;

        let auth = session
            .authenticate_publickey(
                cfg.user.as_str(),
                PrivateKeyWithHashAlg::new(
                    Arc::new(key_pair),
                    session.best_supported_rsa_hash().await?.flatten(),
                ),
            )
            .await
            .context("fallo authenticate_publickey")?;
        if !auth.success() {
            bail!("autenticación publickey fallida para {}", cfg.target());
        }
        Ok(Ssh { session })
    }

    /// Ejecuta un comando remoto y regresa (exit_code, stdout+stderr).
    async fn exec(&mut self, cmd: &str) -> Result<(i32, String)> {
        let mut channel = self
            .session
            .channel_open_session()
            .await
            .context("channel_open_session")?;
        channel
            .exec(true, cmd)
            .await
            .context("exec")?;

        let mut code = None;
        let mut out = Vec::new();
        while let Some(msg) = channel.wait().await {
            match msg {
                ChannelMsg::Data { ref data } => out.extend_from_slice(data),
                ChannelMsg::ExitStatus { exit_status } => code = Some(exit_status as i32),
                _ => {}
            }
        }
        Ok((code.unwrap_or(-1), String::from_utf8_lossy(&out).into_owned()))
    }

    async fn exec_timeout(&mut self, secs: u64, cmd: &str) -> Result<(i32, String)> {
        tokio::time::timeout(Duration::from_secs(secs), self.exec(cmd))
            .await
            .context("timeout esperando respuesta del servidor")?
    }

    pub async fn squeue(&mut self) -> Result<Vec<Job>> {
        // squeue sale con código != 0 cuando la cola está vacía; eso no es error.
        let (_code, out) = self
            .exec_timeout(25, "squeue -h -o '%i|%T|%P|%j|%u|%M|%D|%N|%R'")
            .await?;
        Ok(out.lines().filter_map(parse_job).collect())
    }

    pub async fn sinfo(&mut self) -> Result<Vec<PartRow>> {
        let (_code, out) = self
            .exec_timeout(25, "sinfo -h -o '%P|%a|%l|%D|%t|%N'")
            .await?;
        Ok(out.lines().filter_map(parse_part).collect())
    }

    pub async fn cancel(&mut self, id: &str) -> Result<String> {
        let (code, out) = self.exec_timeout(20, &format!("scancel {id}")).await?;
        if code != 0 {
            bail!("scancel falló (rc={code}): {}", out.trim());
        }
        Ok(format!("job {id} cancelado"))
    }

    pub async fn submit_smoke(&mut self, secs: u32) -> Result<String> {
        let name = format!("tr-smoke-{secs}");
        let script = format!("$HOME/.tokiorush/{name}.sh");
        let cmd = format!(
            "mkdir -p $HOME/.tokiorush && \
printf '#!/bin/bash\\nsleep {secs}\\necho \"smoke {secs}s done\"\\n' > {script} && \
sbatch --time=0-00:06:00 --cpus-per-task=1 --job-name={name} \
--output=$HOME/.tokiorush/%x-%j.out --chdir=$HOME/.tokiorush {script}"
        );
        let (code, out) = self.exec_timeout(25, &cmd).await?;
        if code != 0 {
            bail!("sbatch falló (rc={code}): {}", out.trim());
        }
        Ok(out.trim().to_string())
    }
}

fn parse_job(line: &str) -> Option<Job> {
    let f: Vec<&str> = line.split('|').collect();
    if f.len() < 8 {
        return None;
    }
    Some(Job {
        id: f[0].trim().to_string(),
        state: f[1].trim().to_string(),
        partition: f[2].trim().to_string(),
        name: f[3].trim().to_string(),
        user: f[4].trim().to_string(),
        time: f[5].trim().to_string(),
        nodes: f[6].trim().to_string(),
        nodelist: f[7].trim().to_string(),
        reason: f.get(8).copied().unwrap_or("").trim().to_string(),
    })
}

fn parse_part(line: &str) -> Option<PartRow> {
    let f: Vec<&str> = line.split('|').collect();
    if f.len() < 6 {
        return None;
    }
    Some(PartRow {
        partition: f[0].trim().to_string(),
        avail: f[1].trim().to_string(),
        timelimit: f[2].trim().to_string(),
        nodes: f[3].trim().to_string(),
        state: f[4].trim().to_string(),
        nodelist: f[5].trim().to_string(),
    })
}

// ------------------------------------------------------------------ worker --

pub struct Worker {
    cfg: Option<ConnCfg>,
    ssh: Option<Ssh>,
    ui: mpsc::Sender<UiMsg>,
}

impl Worker {
    pub fn new(ui: mpsc::Sender<UiMsg>) -> Worker {
        Worker {
            cfg: None,
            ssh: None,
            ui,
        }
    }

    pub async fn run(mut self, rx: mpsc::Receiver<Cmd>) {
        loop {
            let mut quit = false;
            while let Ok(cmd) = rx.try_recv() {
                match cmd {
                    Cmd::Quit => {
                        quit = true;
                        break;
                    }
                    Cmd::Connect(cfg) => {
                        self.notify(format!("conectando a {}...", cfg.target()));
                        self.cfg = Some(cfg);
                        self.ssh = None;
                        // primer muestreo inmediato: sin esto la GUI nunca
                        // sabría que conectó (el refresh periódico arranca
                        // sólo tras el primer Data)
                        match self.refresh().await {
                            Ok(snap) => {
                                let _ = self.ui.send(UiMsg::Data(snap));
                            }
                            Err(e) => {
                                let _ = self.ui.send(UiMsg::Error(e));
                            }
                        }
                    }
                    Cmd::Disconnect => {
                        self.ssh = None;
                        self.notify(String::from("desconectado"));
                    }
                    Cmd::Refresh => match self.refresh().await {
                        Ok(snap) => {
                            let _ = self.ui.send(UiMsg::Data(snap));
                        }
                        Err(e) => {
                            let _ = self.ui.send(UiMsg::Error(e));
                        }
                    },
                    Cmd::Cancel(id) => {
                        let res = match self.session().await {
                            Ok(ssh) => ssh.cancel(&id).await.map_err(|e| e.to_string()),
                            Err(e) => Err(e),
                        };
                        match res {
                            Ok(msg) => {
                                let _ = self.ui.send(UiMsg::Status(msg));
                            }
                            Err(e) => {
                                let _ = self.ui.send(UiMsg::Error(format!("scancel: {e}")));
                            }
                        }
                    }
                    Cmd::SubmitSmoke(secs) => {
                        let res = match self.session().await {
                            Ok(ssh) => ssh.submit_smoke(secs).await.map_err(|e| e.to_string()),
                            Err(e) => Err(e),
                        };
                        match res {
                            Ok(msg) => {
                                let _ = self.ui.send(UiMsg::Status(format!("sbatch: {msg}")));
                            }
                            Err(e) => {
                                let _ = self.ui.send(UiMsg::Error(format!("sbatch: {e}")));
                            }
                        }
                    }
                }
            }
            if quit {
                break;
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    }

    /// Devuelve la sesión, reconectando (con reintentos) si es necesario.
    async fn session(&mut self) -> Result<&mut Ssh, String> {
        if self.ssh.is_some() {
            return Ok(self.ssh.as_mut().expect("sesión conectada"));
        }
        let cfg = self
            .cfg
            .clone()
            .ok_or_else(|| String::from("sin destino configurado"))?;
        self.notify(format!("conectando a {}...", cfg.target()));
        for attempt in 1..=120 {
            match Ssh::connect(&cfg).await {
                Ok(s) => {
                    self.ssh = Some(s);
                    self.notify(format!("conectado a {}", cfg.target()));
                    return Ok(self.ssh.as_mut().expect("sesión conectada"));
                }
                Err(e) => {
                    if attempt == 120 {
                        return Err(format!("no se pudo conectar: {e}"));
                    }
                    if attempt % 5 == 0 || attempt == 1 {
                        self.notify(format!("sigue intentando conectar ({e})"));
                    }
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
            }
        }
        unreachable!()
    }

    async fn refresh(&mut self) -> Result<Snapshot, String> {
        let res: Result<(Vec<Job>, Vec<PartRow>, u128), String> = async {
            let ssh = self.session().await?;
            let t = Instant::now();
            let jobs = tokio::time::timeout(Duration::from_secs(30), ssh.squeue())
                .await
                .map_err(|_| "timeout consultando squeue".to_string())?
                .map_err(|e| e.to_string())?;
            let parts = tokio::time::timeout(Duration::from_secs(30), ssh.sinfo())
                .await
                .map_err(|_| "timeout consultando sinfo".to_string())?
                .map_err(|e| e.to_string())?;
            Ok((jobs, parts, t.elapsed().as_millis()))
        }
        .await;

        match res {
            Ok((jobs, parts, ms)) => Ok(Snapshot {
                jobs,
                parts,
                ms,
                fetched_at: Instant::now(),
            }),
            Err(e) => {
                // cualquier fallo invalida la sesión: se reconectará en el próximo refresh
                self.ssh = None;
                Err(e)
            }
        }
    }

    fn notify(&self, msg: String) {
        let _ = self.ui.send(UiMsg::Status(msg));
    }
}

// --------------------------------------------------------------- tests --
//
// Smoke test contra un cluster real: se ejecuta con
//   TOKIORUSH_TEST_TARGET="usuario@host" cargo test -- --ignored
// El target viene del entorno para no dejar datos del cluster en el repo.

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requiere cluster real vía TOKIORUSH_TEST_TARGET"]
    fn worker_conecta_y_muestra_jobs() {
        let target =
            std::env::var("TOKIORUSH_TEST_TARGET").expect("define TOKIORUSH_TEST_TARGET=usuario@host");
        // usuario@host[:puerto]
        let (userhost, port) = match target.rsplit_once(':') {
            Some((h, p)) => (h, p.parse::<u16>().expect("puerto inválido")),
            None => (target.as_str(), 22),
        };
        let (user, host) = match userhost.split_once('@') {
            Some((u, h)) => (u.to_string(), h.to_string()),
            None => (String::new(), userhost.to_string()),
        };
        let key = std::env::var("TOKIORUSH_TEST_KEY")
            .unwrap_or_else(|_| String::from("~/.ssh/id_ed25519"));
        let cfg = ConnCfg {
            host,
            port,
            user,
            key: crate::expand_tilde(&key),
        };

        // el worker necesita su propio runtime tokio (igual que main.rs)
        let (cmd_tx, cmd_rx) = mpsc::channel::<Cmd>();
        let (ui_tx, ui_rx) = mpsc::channel::<UiMsg>();
        std::thread::Builder::new()
            .name("worker-test".into())
            .spawn(move || {
                let rt = tokio::runtime::Builder::new_multi_thread()
                    .enable_all()
                    .build()
                    .unwrap();
                rt.block_on(Worker::new(ui_tx).run(cmd_rx));
            })
            .unwrap();

        let _ = cmd_tx.send(Cmd::Connect(cfg));
        // el worker solo muestrea cuando llega Refresh (igual que el timer de la GUI)
        std::thread::sleep(Duration::from_millis(300));
        let _ = cmd_tx.send(Cmd::Refresh);

        let deadline = Instant::now() + Duration::from_secs(60);
        let mut got_data = false;
        while Instant::now() < deadline {
            match ui_rx.recv_timeout(Duration::from_millis(200)) {
                Ok(UiMsg::Data(snap)) => {
                    assert!(!snap.parts.is_empty(), "sinfo sin particiones");
                    println!("jobs={} partes={}", snap.jobs.len(), snap.parts.len());
                    got_data = true;
                    break;
                }
                Ok(UiMsg::Error(e)) => panic!("error del worker: {e}"),
                Ok(UiMsg::Status(s)) => println!("[status] {s}"),
                Err(_) => continue,
            }
        }
        assert!(got_data, "no llegó UiMsg::Data en 60 s");
    }
}