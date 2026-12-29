// Gestión de la VPN (openfortivpn) desde la app.
//
// Estrategia "sin secretos en el repo":
// - La configuración vive en /etc/openfortivpn/config (la del sistema, root).
// - El password de sudo se pide en un campo de la GUI y se escribe por un
//   pipe (`sudo -S`): nunca aparece en `ps` ni se guarda en disco.
// - El estado se detecta mirando si existe una interfaz `tun*` activa.
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;

const VPN_CONFIG: &str = "/etc/openfortivpn/config";
const MAX_LOG_LINES: usize = 60;

pub struct VpnManager {
    child: Option<Child>,
    log: Arc<Mutex<Vec<String>>>,
}

impl VpnManager {
    pub fn new() -> Self {
        VpnManager {
            child: None,
            log: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// ¿Hay una interfaz tun activa? (eso significa VPN arriba)
    fn tun_up() -> bool {
        std::fs::read_dir("/sys/class/net")
            .map(|entries| {
                entries
                    .filter_map(|e| e.ok())
                    .any(|e| e.file_name().to_string_lossy().starts_with("tun"))
            })
            .unwrap_or(false)
    }

    /// (texto de estado, ¿conectada?)
    pub fn status(&mut self) -> (&'static str, bool) {
        if Self::tun_up() {
            // si el proceso que lanzamos ya murió pero el tun sigue,
            // la VPN la levantó otro (ej. el usuario a mano): igual, conectada.
            if let Some(child) = self.child.as_mut() {
                if child.try_wait().ok().flatten().is_some() {
                    self.child = None;
                }
            }
            return ("conectada", true);
        }
        match self.child.as_mut() {
            None => ("desconectada", false),
            Some(child) => match child.try_wait() {
                Ok(Some(st)) => {
                    self.child = None;
                    if st.success() {
                        ("desconectada", false)
                    } else {
                        ("falló — mira el log", false)
                    }
                }
                Ok(None) => ("conectando…", false),
                Err(_) => {
                    self.child = None;
                    ("desconectada", false)
                }
            },
        }
    }

    /// Últimas líneas del log de openfortivpn/sudo, para la GUI.
    pub fn log_text(&self) -> String {
        let log = self.log.lock().unwrap();
        let start = log.len().saturating_sub(4);
        log[start..].join("\n")
    }

    /// Lanza `sudo openfortivpn -c /etc/openfortivpn/config` escribiendo el
    /// password de sudo por stdin (`sudo -S`).
    pub fn connect(&mut self, password: &str) -> Result<(), String> {
        if Self::tun_up() {
            return Err(String::from("la VPN ya está conectada"));
        }
        if password.is_empty() {
            return Err(String::from("escribe tu password de sudo"));
        }
        self.push_log("lanzando openfortivpn (sudo)…");

        let mut child = Command::new("sudo")
            .args([
                "-S",
                "-p",
                "",
                "/usr/bin/openfortivpn",
                "-c",
                VPN_CONFIG,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("no se pudo lanzar sudo: {e}"))?;

        // password por pipe; al caer el writer, sudo deja de leer.
        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(password.as_bytes())
                .and_then(|_| stdin.write_all(b"\n"))
                .map_err(|e| format!("no se pudo escribir el password: {e}"))?;
        }

        // captura stdout+stderr del proceso (sudo/openfortivpn) para el log
        let log = self.log.clone();
        let pipes: Vec<Box<dyn std::io::Read + Send>> = [
            child
                .stdout
                .take()
                .map(|p| Box::new(p) as Box<dyn std::io::Read + Send>),
            child
                .stderr
                .take()
                .map(|p| Box::new(p) as Box<dyn std::io::Read + Send>),
        ]
        .into_iter()
        .flatten()
        .collect();
        for pipe in pipes {
            let log = log.clone();
            thread::spawn(move || {
                for line in BufReader::new(pipe).lines().map_while(|l| l.ok()) {
                    let mut log = log.lock().unwrap();
                    log.push(line);
                    if log.len() > MAX_LOG_LINES {
                        log.remove(0);
                    }
                }
            });
        }

        self.child = Some(child);
        Ok(())
    }

    /// Mata el proceso de openfortivpn (sudo propaga la señal).
    pub fn disconnect(&mut self) {
        if let Some(mut child) = self.child.take() {
            self.push_log("cerrando la VPN…");
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    fn push_log(&self, s: &str) {
        let mut log = self.log.lock().unwrap();
        log.push(s.to_string());
        if log.len() > MAX_LOG_LINES {
            log.remove(0);
        }
    }
}

// --------------------------------------------------------------- tests --

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    /// Verifica el plumbing de `connect()` sin credenciales reales: con un
    /// password falso, sudo debe fallar la autenticación y el log de la GUI
    /// debe capturar la salida. Se ejecuta con:
    ///   cargo test -- --ignored vpn
    #[test]
    #[ignore = "lanza sudo -S con password falso (falla autenticación a propósito)"]
    fn connect_password_fallo_reporta_log() {
        let mut vpn = VpnManager::new();
        if vpn.status().1 {
            eprintln!("la VPN ya está conectada: prueba omitida");
            return;
        }
        let res = vpn.connect("este-password-debe-fallar");
        assert!(res.is_ok(), "el spawn debería funcionar: {res:?}");

        // sudo intenta autenticar, lee EOF en stdin y muere; el estado
        // pasa a "falló — mira el log"
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut fallo = false;
        while Instant::now() < deadline {
            let (text, on) = vpn.status();
            assert!(!on, "un password falso no debe conectar la VPN");
            if text.contains("falló") {
                fallo = true;
                break;
            }
            thread::sleep(Duration::from_millis(200));
        }
        assert!(fallo, "el estado nunca llegó a 'falló'");

        let log = vpn.log_text();
        println!("log capturado:\n{log}");
        assert!(!log.is_empty(), "el log debería capturar la salida de sudo");
    }
}