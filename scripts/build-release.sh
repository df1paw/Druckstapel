#!/usr/bin/env bash
# Baut alle Release-Artefakte unter Linux:
#   dist/druckstapel-<ver>-linux-x86_64.tar.gz   (Binary + install.sh)
#   dist/druckstapel_<ver>_amd64.deb
#   dist/Druckstapel-<ver>-x64.msi               (Windows, cross-kompiliert)
#   dist/druckstapel-<ver>-windows-x64.exe       (portable)
#
# Voraussetzungen (Debian/Ubuntu):
#   sudo apt install gcc-mingw-w64-x86-64 binutils-mingw-w64-x86-64 msitools wixl dpkg-dev
#   rustup target add x86_64-pc-windows-gnu
#
# Nur einen Teil bauen: ./scripts/build-release.sh linux | windows
set -euo pipefail
cd "$(dirname "$0")/.."
VERSION=$(grep -m1 '^version' Cargo.toml | sed 's/.*"\(.*\)".*/\1/')
WHAT=${1:-all}
mkdir -p dist

build_linux() {
    echo "==> Linux-Build"
    cargo build --release -p druckstapel
    local stage="dist/druckstapel-$VERSION-linux-x86_64"
    rm -rf "$stage" && mkdir -p "$stage"
    cp target/release/druckstapel packaging/linux/* "$stage/"
    cp -r packaging/icons "$stage/icons"
    cp LICENSE-MIT LICENSE-APACHE THIRD-PARTY-LICENSES.txt README.md "$stage/"
    tar -C dist -czf "$stage.tar.gz" "$(basename "$stage")"
    echo "    $stage.tar.gz"

    echo "==> Debian-Paket"
    local deb="dist/deb"
    rm -rf "$deb"
    install -Dm0755 target/release/druckstapel "$deb/usr/bin/druckstapel"
    install -Dm0700 packaging/linux/druckstapel-backend "$deb/usr/lib/cups/backend/druckstapel"
    install -Dm0644 packaging/linux/druckstapel.ppd "$deb/usr/share/druckstapel/druckstapel.ppd"
    install -Dm0644 packaging/linux/druckstapel.desktop "$deb/usr/share/applications/druckstapel.desktop"
    install -Dm0644 packaging/linux/druckstapel-autostart.desktop "$deb/etc/xdg/autostart/druckstapel-autostart.desktop"
    for png in packaging/icons/druckstapel-*.png; do
        sz=$(basename "$png" .png); sz=${sz#druckstapel-}
        install -Dm0644 "$png" "$deb/usr/share/icons/hicolor/${sz}x${sz}/apps/druckstapel.png"
    done
    install -Dm0644 LICENSE-MIT "$deb/usr/share/doc/druckstapel/LICENSE-MIT"
    install -Dm0644 LICENSE-APACHE "$deb/usr/share/doc/druckstapel/LICENSE-APACHE"
    install -Dm0644 THIRD-PARTY-LICENSES.txt "$deb/usr/share/doc/druckstapel/THIRD-PARTY-LICENSES.txt"
    mkdir -p "$deb/DEBIAN"
    cat > "$deb/DEBIAN/control" <<CTRL
Package: druckstapel
Version: $VERSION
Section: utils
Priority: optional
Architecture: amd64
Depends: cups, cups-filters, libc6, libxkbcommon0, libgl1 | libegl1
Maintainer: Andreas Weller <druckstapel@example.invalid>
Homepage: https://www.andreas-weller.de
Description: Virtueller Sammeldrucker
 Druckaufträge aus beliebigen Programmen sammeln, Seiten löschen und
 umsortieren, verkleinert (2/4/8 auf 1) oder als Broschüre drucken,
 automatischer oder manueller Duplex mit Kalibrierung.
CTRL
    cat > "$deb/DEBIAN/postinst" <<'POST'
#!/bin/sh
set -e
install -dm0755 /var/spool/druckstapel
if command -v lpadmin >/dev/null 2>&1; then
    systemctl try-restart cups 2>/dev/null || true
    lpadmin -p Druckstapel -E -v druckstapel:/ -P /usr/share/druckstapel/druckstapel.ppd \
        -D "Druckstapel – Aufträge sammeln" -o printer-is-shared=false || \
        echo "Hinweis: Drucker konnte nicht angelegt werden – später mit 'sudo druckstapel install-printer'."
fi
exit 0
POST
    cat > "$deb/DEBIAN/prerm" <<'PRERM'
#!/bin/sh
lpadmin -x Druckstapel 2>/dev/null || true
exit 0
PRERM
    chmod 0755 "$deb/DEBIAN/postinst" "$deb/DEBIAN/prerm"
    dpkg-deb --root-owner-group --build "$deb" "dist/druckstapel_${VERSION}_amd64.deb" >/dev/null
    rm -rf "$deb"
    echo "    dist/druckstapel_${VERSION}_amd64.deb"
}

build_windows() {
    echo "==> Windows-Build (cross, x86_64-pc-windows-gnu)"
    local missing=0
    for t in x86_64-w64-mingw32-gcc x86_64-w64-mingw32-dlltool wixl; do
        if ! command -v "$t" >/dev/null; then echo "    FEHLT: $t" >&2; missing=1; fi
    done
    if [ "$missing" = 1 ]; then
        echo "    Installation (Debian/Ubuntu): sudo apt install gcc-mingw-w64-x86-64 binutils-mingw-w64-x86-64 msitools wixl" >&2
        exit 1
    fi
    if command -v rustup >/dev/null; then rustup target add x86_64-pc-windows-gnu >/dev/null; fi
    cargo build --release -p druckstapel --target x86_64-pc-windows-gnu
    local exe=target/x86_64-pc-windows-gnu/release/druckstapel.exe
    cp "$exe" "dist/druckstapel-$VERSION-windows-x64.exe"
    echo "    dist/druckstapel-$VERSION-windows-x64.exe"

    echo "==> MSI (wixl)"
    # LIESMICH als CRLF-Textdatei
    sed 's/$/\r/' packaging/windows/LIESMICH.txt > dist/LIESMICH.txt
    wixl -a x64 \
        -D Version="$VERSION" \
        -D ExePath="$exe" \
        -D ReadmePath=dist/LIESMICH.txt \
        -o "dist/Druckstapel-$VERSION-x64.msi" \
        packaging/windows/druckstapel.wxs
    rm -f dist/LIESMICH.txt
    echo "    dist/Druckstapel-$VERSION-x64.msi"
}

case "$WHAT" in
    linux) build_linux ;;
    windows) build_windows ;;
    all) build_linux; build_windows ;;
    *) echo "Aufruf: $0 [all|linux|windows]" >&2; exit 1 ;;
esac
