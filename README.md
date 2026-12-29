# tokiorush

Dashboard de jobs SLURM con GUI nativa (**Slint**), SSH puro sin OpenSSH
local (**russh** + **tokio**), y gestión de la VPN del cluster
(**openfortivpn**) desde la misma ventana.

## Características

- **GUI con Slint**: tabla de jobs (`squeue`) con filtro por nombre,
  pestañas *Jobs* / *Particiones* (`sinfo`), checkboxes de auto-refresh y
  "solo mis jobs".
- **SSH con russh**: autenticación solo por clave pública, sin depender
  del `ssh` del sistema. Reconexión automática si se cae la sesión.
- **Smoke-jobs y cancelación**: lanza `sbatch` de prueba y `scancel` con
  doble confirmación, sin salir de la ventana.
- **VPN openfortivpn**: conecta/desconecta la VPN del cluster desde la
  GUI. El password de sudo se escribe en un campo temporal: nunca se
  guarda en disco ni aparece en `ps` (se pasa por un pipe a `sudo -S`).
- Estado de la VPN detectado mirando la interfaz `tun*` del sistema; el
  log de openfortivpn queda visible en la ventana.

## Requisitos

- Linux (Wayland o X11) con GTK/Qt para la GUI de Slint.
- Un cluster con **SLURM** (`squeue`, `sinfo`, `sbatch`, `scancel`).
- Una **clave SSH autorizada** en el cluster (auth pública).
- Para la VPN: `openfortivpn` instalado y `/etc/openfortivpn/config`
  con la configuración del gateway (tu usuario debe poder usar sudo).
- Rust 1.89 o superior (MSRV de russh).

## Instalación

```sh
git clone https://github.com/3LCONEJO/tokiorush.git
cd tokiorush
cargo build --release
install -m 755 target/release/tokiorush ~/.local/bin/
```

### Configura tu clave SSH

```sh
ssh-keygen -t ed25519        # si aún no tienes clave
ssh-copy-id usuario@host     # autoriza tu clave pública en el cluster
```

> **Seguridad:** actualmente tokiorush acepta la clave del servidor sin
> verificación (sin `known_hosts`). Verifícala a mano la primera vez si te
> importa (`ssh-keyscan host`), o espera la implementación TOFU.

## Uso

```
tokiorush [usuario@host[:puerto]] [ruta-clave]
```

- `<usuario@host[:puerto]>` — destino SSH del cluster (opcional: también
  se puede escribir en la GUI; el argumento solo pre-llena el campo).
- `[ruta-clave]` — clave privada; por defecto `~/.ssh/id_ed25519`.

Ejemplos:

```sh
tokiorush alice@mi-cluster.universidad.edu   # pre-llena y listo
tokiorush                                    # todo desde la GUI
```

### Flujo en la GUI

1. Escribe `usuario@host` (o deja el pre-llenado) y pulsa **Conectar al
   cluster** (o Enter en el campo).
2. Los jobs aparecen en la pestaña *Jobs*; particiones en *Particiones*.
3. Si el cluster solo es alcanzable por VPN: pulsa **Conectar VPN**,
   escribe tu password de sudo en el campo (se usa una sola vez, por
   pipe) y pulsa Enter. Cuando la interfaz `tun*` sube, la pastilla de
   estado cambia a *VPN activa*; ahora conecta al cluster.
4. **Desconectar VPN** mata el proceso de openfortivpn.

### Notas

- El smoke-job escribe sus scripts y logs en `~/.tokiorush/` del home
  remoto.
- Comandos remotos que usa: `squeue`, `sinfo`, `sbatch`, `scancel`.
- Si la sesión SSH se cae, el worker reintenta solo; el estado se ve en
  la pastilla del header.
- Auto-refresh cada 3 s (desactivable con el checkbox).

## Arquitectura

- `src/ssh.rs` — sesión russh (`Handle` + auth publickey), worker con
  reconexión automática en un hilo con runtime tokio propio; comandos
  `squeue`, `sinfo`, `scancel`, `sbatch`. Se comunica con la GUI por dos
  canales `mpsc` (UI → worker: comandos; worker → UI: snapshots/estado).
- `src/vpn.rs` — `VpnManager`: lanza `sudo -S openfortivpn --config ...`
  con el password por pipe, detecta la VPN por `/sys/class/net/tun*` y
  captura el log de openfortivpn para mostrarlo en la GUI.
- `src/ui.slint` — interfaz Slint (ventana, pestañas, tabla de jobs,
  formularios de conexión/VPN, confirmaciones).
- `src/main.rs` — glue Slint ↔ worker: timer de 250 ms que drena mensajes
  del worker, refresca datos y sondea el estado de la VPN.

El worker SSH vive en un hilo separado de la GUI; la ventana sigue
respondiendo aunque el cluster esté lento o caído.

## Seguridad

- Los passwords (VPN y sudo) solo viven en memoria del proceso y se
  consumen por pipe; nunca se escriben en disco ni en el historial.
- El smoke test de integración lee el destino de `TOKIORUSH_TEST_TARGET`
  (nunca hardcodea clusters ajenos):
  `TOKIORUSH_TEST_TARGET="usuario@host" cargo test -- --ignored`.