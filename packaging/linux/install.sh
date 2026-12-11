#!/bin/sh
# Installiert Druckstapel systemweit und richtet den virtuellen CUPS-Drucker ein.
# Aufruf als root im entpackten Archiv: sudo ./install.sh   (Deinstallation: sudo ./install.sh --remove)
set -e
PREFIX=${PREFIX:-/usr}
CUPS_BACKEND_DIR=$(cups-config --serverbin 2>/dev/null || echo /usr/lib/cups)/backend
HERE=$(cd "$(dirname "$0")" && pwd)

if [ "$(id -u)" -ne 0 ]; then echo "Bitte als root ausführen (sudo)." >&2; exit 1; fi

if [ "$1" = "--remove" ]; then
    lpadmin -x Druckstapel 2>/dev/null || true
    rm -f "$PREFIX/bin/druckstapel" "$CUPS_BACKEND_DIR/druckstapel" \
          "$PREFIX/share/applications/druckstapel.desktop" /etc/xdg/autostart/druckstapel-autostart.desktop
    rm -rf "$PREFIX/share/druckstapel"
    rm -f "$PREFIX"/share/icons/hicolor/*/apps/druckstapel.png
    echo "Druckstapel entfernt (gesammelte Aufträge unter /var/spool/druckstapel bleiben erhalten)."
    exit 0
fi

install -Dm0755 "$HERE/druckstapel" "$PREFIX/bin/druckstapel"
install -Dm0700 "$HERE/druckstapel-backend" "$CUPS_BACKEND_DIR/druckstapel"
install -Dm0644 "$HERE/druckstapel.ppd" "$PREFIX/share/druckstapel/druckstapel.ppd"
install -Dm0644 "$HERE/druckstapel.desktop" "$PREFIX/share/applications/druckstapel.desktop"
install -Dm0644 "$HERE/druckstapel-autostart.desktop" /etc/xdg/autostart/druckstapel-autostart.desktop
for png in "$HERE"/icons/druckstapel-*.png; do
    sz=$(basename "$png" .png); sz=${sz#druckstapel-}
    install -Dm0644 "$png" "$PREFIX/share/icons/hicolor/${sz}x${sz}/apps/druckstapel.png"
done
gtk-update-icon-cache -q "$PREFIX/share/icons/hicolor" 2>/dev/null || true
install -dm0755 /var/spool/druckstapel

# AppArmor/SELinux erlauben Backends mit Root-Rechten i. d. R.; CUPS neu laden
systemctl restart cups 2>/dev/null || service cups restart 2>/dev/null || true
sleep 1
lpadmin -p Druckstapel -E -v druckstapel:/ -P "$PREFIX/share/druckstapel/druckstapel.ppd" \
        -D "Druckstapel – Aufträge sammeln" -o printer-is-shared=false
echo "Fertig. Drucker „Druckstapel“ ist eingerichtet. Starte „druckstapel“ oder melde dich neu an (Autostart)."
