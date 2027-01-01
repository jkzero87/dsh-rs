#!/bin/sh
# Instala (o desinstala, con el argumento "uninstall") el arranque de los
# offsets de reloj: herramienta y script en /usr/local/sbin, conf en /etc,
# unidades en /etc/systemd/system, timer habilitado. El servicio no se arranca:
# lo dispara vram-clock.timer 2 minutos despues del arranque.
#
# uso como root: sudo tools/vram-clock/install.sh [uninstall]
#
# todo lo que se instala queda propiedad de root y sin escritura para el
# resto: el servicio solo ejecuta copias de root, nunca archivos del repo.
set -eu

SRC=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
REPO=$SRC/..
TOOL_SRC=$REPO/vram_clock.py
APPLY_SRC=$SRC/vram-clock-apply
CONF_SRC=$SRC/vram-clock.conf
UNIT_SRC_DIR=$SRC

DEST_BIN=/usr/local/sbin
DEST_CONF=/etc/vram-clock.conf
DEST_UNIT_DIR=/etc/systemd/system
SERVICE=$DEST_UNIT_DIR/vram-clock.service
TIMER=$DEST_UNIT_DIR/vram-clock.timer
STATE_DIR=/var/lib/vram-clock

if [ "$(id -u)" -ne 0 ]; then
    echo "necesita root: sudo $0 ${1:-}" >&2
    exit 1
fi

for f in "$TOOL_SRC" "$APPLY_SRC" "$CONF_SRC" "$UNIT_SRC_DIR/vram-clock.service" "$UNIT_SRC_DIR/vram-clock.timer"; do
    [ -f "$f" ] || { echo "falta $f" >&2; exit 1; }
done

if [ "${1:-}" = uninstall ]; then
    # primero se para el servicio, mientras su script sigue instalado: el
    # ExecStop revoca los offsets y quita el marcador de sesion activa. Si se
    # borraran los archivos antes, los offsets quedarian aplicados y el
    # marcador se leeria como un fallo en la siguiente instalacion.
    systemctl stop vram-clock.service 2>/dev/null || true
    systemctl disable --now vram-clock.timer 2>/dev/null || true
    rm -f "$SERVICE" "$TIMER" "$DEST_BIN/vram_clock.py" "$DEST_BIN/vram-clock-apply" "$DEST_CONF"
    rm -rf "$STATE_DIR"
    systemctl daemon-reload
    echo "desinstalado: unidades, copias de $DEST_BIN y $STATE_DIR eliminados; $DEST_CONF se quita siempre, editada o no"
    exit 0
fi

[ "${1:-}" = "" ] || { echo "uso: $0 [uninstall]" >&2; exit 2; }

install -o root -g root -m 0755 "$TOOL_SRC" "$DEST_BIN/vram_clock.py"
install -o root -g root -m 0755 "$APPLY_SRC" "$DEST_BIN/vram-clock-apply"

# una conf existente se conserva; solo se instala si falta
if [ -e "$DEST_CONF" ]; then
    echo "conservando $DEST_CONF existente"
else
    install -o root -g root -m 0644 "$CONF_SRC" "$DEST_CONF"
fi

install -o root -g root -m 0644 "$UNIT_SRC_DIR/vram-clock.service" "$SERVICE"
install -o root -g root -m 0644 "$UNIT_SRC_DIR/vram-clock.timer" "$TIMER"

systemctl daemon-reload
systemctl enable vram-clock.timer
echo "instalado; el timer aplica los offsets 2 min despues del arranque"
echo "para revisar: systemctl status vram-clock.timer; journalctl -u vram-clock.service"
echo "para desinstalar: sudo $0 uninstall"