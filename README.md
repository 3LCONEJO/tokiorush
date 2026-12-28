# tokiorush

Dashboard interactivo de jobs SLURM en la terminal, con SSH puro (sin OpenSSH
local): **russh** (cliente SSH) + **tokio** (async) + **ratatui** (TUI).

```
┌ tokiorush  jsuazo@fenix.lavis.unam.mx:22 ● jobs:238 R:80 PD:158 AUTO ┐
│  JOBID    ST      TIME      NODES  PARTITION   NAME        USER      │
│▸ 525048   RUN     1:14      1      defq        tr-smoke-240 jsuazo   │
└──────────────────────────────────────────────────────────────────────┘
```

## Uso

```sh
cargo run --release -- [usuario@host[:puerto]] [ruta-clave]
# por defecto: jsuazo@fenix.lavis.unam.mx con ~/.ssh/id_ed25519
```

Requiere una clave SSH ya autorizada en el cluster (`ssh-copy-id` o
equivalente). Autenticación solo con publickey.

## Teclas

| Tecla | Acción |
|---|---|
| `↑` / `↓` / `j` / `k` | navegar la tabla de jobs |
| `r` | refrescar ahora |
| `p` | pausar / reanudar auto-refresh (cada 3 s) |
| `u` | alternar "solo mis jobs" |
| `n` | lanzar smoke-job (`sleep 60` en `defq`) |
| `c` | cancelar job seleccionado (pide confirmación `y/n`) |
| `?` | ayuda |
| `q` / `Esc` | salir |

## Arquitectura

- `src/ssh.rs` — sesión russh (`Handle` + auth publickey), worker con
  reconexión automática, y comandos remotos: `squeue`, `sinfo`, `scancel`,
  `sbatch`. Parseo de salidas con formato `|`.
- `src/ui.rs` — render ratatui: header con contadores, tabla de jobs con
  colores por estado, panel de particiones, popups de ayuda/confirmación.
- `src/main.rs` — event loop: `crossterm` para teclado, dos canales `mpsc`
  (UI → worker: comandos; worker → UI: snapshots/estado/errors).

El worker SSH corre en una tarea tokio separada; si la sesión se cae, se
reconecta solo (intento cada 2 s) y la UI lo muestra en el header (● / ○).