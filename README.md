# tokiorush

Dashboard interactivo de jobs SLURM en la terminal, con SSH puro (sin
OpenSSH local): **russh** (cliente SSH en Rust) + **tokio** (async) +
**ratatui** (TUI).

```
 tokiorush  alice@mi-cluster.univ.edu:22 ● jobs:238 R:80 PD:158 AUTO
┌ Jobs — todo el cluster (238 visibles) ─────────────────────────────────────┐
│  JOBID    ST      TIME      NODES  PARTITION   NAME         USER           │
│▸ 525048   RUN     1:14      1      batch       train-1d     alice          │
│  524999   RUN     1:43:11   1      avx512      2d-comp      bob            │
│  524407   PEND    0:00      1      batch       mapping      carlos         │
└────────────────────────────────────────────────────────────────────────────┘
┌ Particiones — sinfo ───────────────────────────────────────────────────────┐
│PARTITION    AVAIL  TIMELIMIT  NODES  STATE    NODELIST                     │
│batch*       up     infinite   4      mix      node[04-07]                  │
└────────────────────────────────────────────────────────────────────────────┘
```

## Características

- Tabla de jobs del cluster (`squeue`) con colores por estado y filtro
  "solo mis jobs".
- Panel de particiones (`sinfo`).
- Auto-refresh cada 3 s (pausable), latencia visible en el header.
- Lanzar un smoke-job (`sbatch`) y cancelar jobs (`scancel`) con
  confirmación, sin salir del dashboard.
- SSH implementado con russh: autenticación solo por clave pública, sin
  depender del `ssh` del sistema.
- Reconexión automática si se cae la sesión (● / ○ en el header).

## Requisitos

- Linux o macOS (cualquier terminal).
- Un cluster con **SLURM** (`squeue`, `sinfo`, `sbatch`, `scancel`).
- Una **clave SSH autorizada** en el cluster (auth pública; sin
  contraseñas ni 2FA interactivo).
- Rust 1.89 o superior (MSRV de russh).

## Instalación

1. Instala Rust si no lo tienes:

   ```sh
   curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
   ```

2. Compila e instala:

   ```sh
   git clone https://github.com/3LCONEJO/tokiorush.git
   cd tokiorush
   cargo build --release
   # el binario queda en target/release/tokiorush
   ```

3. (Opcional) ponlo en tu PATH:

   ```sh
   install -m 755 target/release/tokiorush ~/.local/bin/
   ```

### Configura tu clave SSH

tokiorush habla SSH directamente (russh), pero el esquema de claves es el
habitual:

```sh
ssh-keygen -t ed25519        # si aún no tienes clave
ssh-copy-id usuario@host     # autoriza tu clave pública en el cluster
```

> **Seguridad:** actualmente tokiorush acepta la clave del servidor sin
> verificación (sin `known_hosts`). Verifícala a mano la primera vez si te
> importa (`ssh-keyscan host`), o espera la implementación TOFU.

## Uso

```
tokiorush <usuario@host[:puerto]> [ruta-clave]
```

- `<usuario@host[:puerto]>` — destino SSH del cluster (obligatorio).
- `[ruta-clave]` — clave privada; por defecto `~/.ssh/id_ed25519`.

Ejemplos:

```sh
tokiorush alice@mi-cluster.universidad.edu
tokiorush bob@hpc.example.org:2222 ~/.ssh/id_rsa
```

### Teclas

| Tecla | Acción |
|---|---|
| `↑` / `↓` / `j` / `k` | navegar la tabla de jobs |
| `r` | refrescar ahora |
| `p` | pausar / reanudar auto-refresh |
| `u` | alternar "solo mis jobs" |
| `n` | lanzar smoke-job (`sleep 60` en la partición por defecto del cluster) |
| `c` | cancelar job seleccionado (pide confirmación `y`/`n`) |
| `?` | ayuda |
| `q` / `Esc` | salir |

### Notas

- El smoke-job de `n` escribe sus scripts y logs en `~/.tokiorush/` del
  home remoto.
- Comandos remotos que usa: `squeue`, `sinfo`, `sbatch`, `scancel`.
- Si la sesión SSH se cae, el worker reintenta cada 2 s sin morir; el
  estado se ve en el header (● conectado / ○ reconectando).

## Arquitectura

- `src/ssh.rs` — sesión russh (`Handle` + auth publickey), worker con
  reconexión automática, y comandos remotos: `squeue`, `sinfo`, `scancel`,
  `sbatch`. Parseo de salidas con formato `|`.
- `src/ui.rs` — render ratatui: header con contadores, tabla de jobs con
  colores por estado, panel de particiones, popups de ayuda/confirmación.
- `src/main.rs` — event loop: `crossterm` para teclado, dos canales `mpsc`
  (UI → worker: comandos; worker → UI: snapshots/estado/errores).

El worker SSH corre en una tarea tokio separada del loop de la UI; la
terminal se restaura incluso si hay un panic.