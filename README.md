# Druckstapel

Virtueller Sammeldrucker für **Linux und Windows**:
Man druckt aus jedem beliebigen Programm auf den Drucker **„Druckstapel“**.
Die App öffnet sich dann von selbst und sammelt die Aufträge. Dort kann man
Seiten bearbeiten und schließlich alles platzsparend auf den echten Drucker geben.

## Funktionen

| Bereich | Funktion |
|---|---|
| Sammeln | Virtueller Drucker für alle Programme · Fenster öffnet sich bei neuem Auftrag · Aufträge aus mehreren Programmen zusammenführen · PDFs per Dialog oder Drag & Drop hinzufügen |
| Seiten | Druckvorschau für jedes Programm · Löschen (Doppelklick / Entf) · Verschieben (Ziehen) · Drehen · Leerseiten einfügen · **Leerseiten automatisch entfernen** · **Weiße Ränder abschneiden** (Inhalt wird größer) |
| Layout | 1, 2, 4, 6, 8, 9 oder 16 Seiten pro Blatt (Raster und Ausrichtung automatisch) · **Broschüre** (Rückstichheftung, Seitenfolge 4n) · Rand, Abstand, Rahmen, rechts-nach-links |
| Bearbeitung | **Graustufen** · **Tinte sparen** (aufhellen) · **Nur Text** (Bilder entfernen) · **Wasserzeichen** diagonal · **Briefpapier** (PDF unter die erste bzw. alle Seiten) · **Bundrand** für Lochung/Bindung, auf Rückseiten gespiegelt · **Lochmarken** 2- oder 4-fach |
| Markieren | Stift, Text-Stempel und **gespeicherte Unterschrift** direkt auf der Seite (bleiben Vektoren) |
| Drucken | Einseitig · **automatischer Duplex** · **manueller Duplex** (Vorderseiten, Stapel wenden, Rückseiten) · Kopien · als PDF speichern |
| Kalibrierung | Testseiten-Assistent ermittelt pro Drucker, ob Rückseiten **gedreht** und/oder in **umgekehrter Reihenfolge** gedruckt werden müssen (getrennt für Hoch- und Querformat) |
| Archiv | Gedruckte Aufträge werden mit Zeitstempel archiviert und lassen sich wieder öffnen |

## Aufbau

```
crates/druckstapel-core   plattformunabhängige Logik (reines Rust, lopdf)
  pdf.rs          Seiten als Form-XObjects auf Blätter setzen (Text bleibt Vektor)
  layout.rs       N-up, Broschüre, Bundrand
  effects.rs      Graustufen, Aufhellen, Wasserzeichen, Lochmarken, Markierungen
  duplex.rs       Druckdurchgänge, Druckerprofile
  calibration.rs  Testseiten und Auswertung
  session.rs      Sammelsitzung, Seitenliste, Ausgabe
crates/druckstapel        Programm: Oberfläche (egui), Kommandozeile, Druck-Backends
  render.rs       Rastern mit hayro (reines Rust, für Vorschau und Windows-Druck)
  analysis.rs     Leerseiten- und Randerkennung
  printing.rs     Linux: CUPS (lp) · Windows: GDI
  capture.rs      Aufträge entgegennehmen, virtuellen Drucker einrichten
packaging/linux   CUPS-Backend, PPD, Desktop-Dateien, install.sh
packaging/windows MSI-Definition (wixl)
```

Es gibt keine nativen Abhängigkeiten außer der Systembibliothek (kein Ghostscript,
kein pdfium, kein Qt/GTK). Deshalb lässt sich Windows sauber unter Linux cross-kompilieren.

### So kommt ein Druckauftrag an

* **Linux:** Die CUPS-Warteschlange „Druckstapel“ hat ein eigenes Backend
  (`/usr/lib/cups/backend/druckstapel`). CUPS wandelt alles (Text, PostScript, PDF)
  in PDF um. Das Backend legt die Datei unter `/var/spool/druckstapel/<benutzer>/` ab.
* **Windows:** Der Drucker „Druckstapel“ verwendet den eingebauten Treiber
  *Microsoft Print To PDF* mit einem lokalen Port `\\.\pipe\druckstapel`.
  Die laufende App liest die PDF-Daten über diese Named Pipe.

Die App startet beim Anmelden minimiert (Autostart) und fragt den Eingang ab.
Kommt ein Auftrag an, holt sie ihr Fenster nach vorne.

## Bauen

Alles wird unter Linux gebaut, auch das Windows-Installationspaket:

```bash
sudo apt install gcc-mingw-w64-x86-64 binutils-mingw-w64-x86-64 msitools wixl dpkg-dev
rustup target add x86_64-pc-windows-gnu

cargo test --workspace
./scripts/build-release.sh          # oder: linux | windows
```

Ergebnis in `dist/`:

* `druckstapel-<ver>-linux-x86_64.tar.gz` (Binary + `install.sh`)
* `druckstapel_<ver>_amd64.deb`
* `Druckstapel-<ver>-x64.msi` (installiert, richtet den Drucker ein, Autostart)
* `druckstapel-<ver>-windows-x64.exe` (portabel)

Die GitHub-Action `.github/workflows/release.yml` macht dasselbe bei jedem Push.
Bei einem Tag `v*` hängt sie die Dateien an ein Release.

## Installieren

* **Debian/Ubuntu:** `sudo apt install ./druckstapel_<ver>_amd64.deb`
* **Andere Linux-Systeme:** Archiv entpacken, `sudo ./install.sh` (Entfernen: `sudo ./install.sh --remove`)
* **Windows:** MSI ausführen (Administratorrechte für die Druckereinrichtung)

## Kommandozeile

```bash
druckstapel                                   # Oberfläche
druckstapel print a.pdf b.pdf -l 4 --printer Laser --duplex auto
druckstapel impose bericht.pdf -l booklet -o heft.pdf --duplex manual   # → heft-vorne.pdf / heft-hinten.pdf
druckstapel impose scan.pdf --remove-blank --autocrop --gray --watermark ENTWURF -o out.pdf
druckstapel impose brief.pdf --letterhead kopf.pdf --binding 20 --punch 2 -o out.pdf
druckstapel calibrate manual-portrait --printer Laser
druckstapel add datei.pdf                     # in den Sammeleingang legen
druckstapel printers | profiles | install-printer | uninstall-printer
```

## Duplex-Kalibrierung: so funktioniert sie

Doppelseitige Blätter werden immer **wie eine Buchseite seitlich umgeblättert**.
Wie ein Drucker die Rückseite dreht, hängt vom Gerät, vom Papierweg und davon
ab, wie man den Stapel wieder einlegt. Deshalb wird es gemessen statt geraten:

* **Manueller Duplex:** Zuerst werden zwei Vorderseiten „1“ und „2“ gedruckt, jeweils mit Pfeil nach oben.
  Dann legt man den Stapel wie angezeigt wieder ein. Danach kommen die Rückseiten „A“ und „B“.
  Anschließend beantwortet man: Welcher Buchstabe steht hinter der 1? Wohin zeigt der Pfeil?
  *B* → Rückseiten rückwärts drucken. *Pfeil unten* → Rückseiten um 180° drehen.
  *Kein Buchstabe* → die Einlege-Anweisung wird umgestellt und der Test wiederholt.
* **Automatischer Duplex:** Ein Blatt; abgefragt wird nur die Pfeilrichtung.

Beides wird getrennt für **Hochformat** (normale Dokumente, 4/9 auf 1) und
**Querformat** (Broschüre, 2/8 auf 1) gespeichert, pro Drucker in
`drucker-profile.json`.

## Stand und bekannte Grenzen

* Linux ist mit echtem CUPS getestet: Abfangen, Sammeln, Ausgabe mit Duplex-Optionen.
* Windows (Abfangen über Pipe-Port, Infobereich-Symbol, Start bei Druckauftrag über den
  Aufgabenplaner, GDI-Druck) wurde auf einem echten Windows-Rechner ausprobiert und funktioniert.
  Die Windows-Teile werden unter Linux nur cross-kompiliert, nicht automatisch getestet.
* macOS wird nicht unterstützt (der Kern wäre portierbar, das Abfangen der Aufträge nicht ohne Weiteres).
* Bilder, die direkt im Seiteninhalt stehen (Inline-Images), entfernt „Nur Text“ noch nicht.
* Graustufen werden im PDF über den Mischmodus *Saturation* erzeugt. Zusätzlich wird der
  Drucker im Schwarzweißmodus angesteuert.
* Seitenbearbeitungen (Drehen, Zuschnitt, Markierungen) gelten für die laufende Sitzung.
  Die gesammelten Aufträge selbst bleiben über einen Neustart erhalten.

## Lizenz

Copyright © 2026 [Andreas Weller](https://www.andreas-weller.de)

Wahlweise unter einer der beiden Lizenzen, nach Ihrer Wahl:

* [MIT-Lizenz](LICENSE-MIT)
* [Apache License 2.0](LICENSE-APACHE)

Die Lizenzen der verwendeten Bibliotheken stehen in
[THIRD-PARTY-LICENSES.txt](THIRD-PARTY-LICENSES.txt) und im „Über“-Dialog des Programms.
Die Liste wird mit `cargo metadata` erzeugt und sollte bei geänderten Abhängigkeiten aktualisiert werden.
Beiträge werden, sofern nicht anders vermerkt, unter denselben Lizenzen angenommen.

## Entwicklung und Veröffentlichung

* `cargo test --workspace` führt die Tests aus. Die Action **CI** macht das bei jedem Push und
  Pull Request unter Linux und Windows.
* Ein Release entsteht so: Version in der obersten `Cargo.toml` erhöhen, committen, dann

  ```
  git tag v0.1.0
  git push origin main v0.1.0
  ```

  Die Action **Release** prüft, dass Tag und Version übereinstimmen, baut `.deb`, `.tar.gz`,
  `.msi` und die portable `.exe`, erzeugt Prüfsummen und legt alles als GitHub-Release ab.
  Sie lässt sich auch manuell starten (Actions → Release → Run workflow); dann liegen die Pakete
  nur als Artefakt des Laufs vor.
