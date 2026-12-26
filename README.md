# Soubory

Správce souborů pro Windows 11 ve stylu Finderu. Může nahradit Průzkumník souborů pro otevírání
složek, disků a Win+E. Rychlé vyhledávání v názvech všech souborů, náhledy (mezerník), karty,
štítky a vlastní ikony pro všechny běžné typy souborů.

*A Finder-style file manager for Windows 11 that can take over from File Explorer for folders,
drives and Win+E. The interface is in Czech. Licensed under GPL-3.0-or-later.*

> **Testovací verze.** Soubory jsou ve vývoji a zatím je používá jen pár lidí. Instalace mění jen
> nastavení tvého uživatelského účtu a jde kdykoli vrátit (viz níže).

## Stažení a instalace

**[Stáhnout Soubory 0.1.0-beta.4](https://github.com/malaveselahranolka/soubory/releases/download/v0.1.0-beta.4/Soubory-0.1.0-beta.4-setup.exe)**
(instalátor pro 64bitová Windows 10 a 11; další verze najdeš v
[Releases](https://github.com/malaveselahranolka/soubory/releases)).

Stažený soubor spusť a projdi průvodce. Instaluje se jen pro tvůj účet, bez práv správce, a nabídne,
aby se složky, disky a Win+E otevíraly v Souborech místo Průzkumníka.

- Instalátor zatím není digitálně podepsaný, takže Windows SmartScreen může varovat. Klikni na
  **Další informace** a pak **Přesto spustit**.
- Zpět na Průzkumník souborů: odinstaluj Soubory v Nastavení › Aplikace, nebo spusť instalátor znovu
  a volbu zruš.

### Když se složky přestanou otevírat

Může se to stát, když `fm.exe` zmizí bez odinstalace, třeba ho smaže antivirus. Nejjednodušší je
spustit instalátor znovu. Když to nejde, stiskni Win+R, spusť `cmd` a vlož tyto příkazy; složky pak
zase otevírá Průzkumník. Příkaz, který ohlásí chybu, nenašel co mazat, a nevadí to.

```bat
reg delete "HKCU\Software\Classes\Directory\shell\open" /f
reg delete "HKCU\Software\Classes\Directory\shell" /ve /f
reg delete "HKCU\Software\Classes\Drive\shell\open" /f
reg delete "HKCU\Software\Classes\Drive\shell" /ve /f
reg delete "HKCU\Software\Classes\Folder\shell\explore" /f
reg delete "HKCU\Software\Classes\CLSID\{52205fd8-5dfb-447d-801a-d0b52f2e83e1}\shell\opennewwindow" /f
reg delete "HKCU\Software\Classes\CLSID\{52205fd8-5dfb-447d-801a-d0b52f2e83e1}\shell\open" /f
reg delete "HKCU\Software\Classes\CLSID\{20D04FE0-3AEA-1069-A2D8-08002B30309D}\shell\open" /f
reg delete "HKCU\Software\Classes\CLSID\{20D04FE0-3AEA-1069-A2D8-08002B30309D}\shell" /ve /f
reg delete "HKCU\Software\Classes\CLSID\{645FF040-5081-101B-9F08-00AA002F954E}\shell\open" /f
reg delete "HKCU\Software\Classes\CLSID\{645FF040-5081-101B-9F08-00AA002F954E}\shell" /ve /f
reg delete "HKCU\Software\Classes\CLSID\{F02C1A0D-BE21-4350-88B0-7367FC96EF3C}\shell\open" /f
reg delete "HKCU\Software\Classes\CLSID\{F02C1A0D-BE21-4350-88B0-7367FC96EF3C}\shell" /ve /f
reg delete "HKCU\Software\fm" /v Redirect /f
```

## Co umí

- Zobrazení ikony, seznam, sloupce, galerie, dlaždice a názvy; karty; dva panely vedle sebe
  i s porovnáním jejich obsahu; postranní panel s disky a štítky, volitelně strom složek.
- Stažené soubory a snímky obrazovky od nejnovějších; každá složka si pamatuje své zobrazení.
- V seznamu filtr v záhlaví sloupců, sloupce ze všech vlastností, které Windows znají, a seskupení
  podle kteréhokoli z nich.
- Vyhledávání v názvech souborů na pevných discích (vlastní index; co v něm není, prohledá na
  vyžádání) i v obsahu souborů, uložená hledání.
- Rychlý náhled (mezerník): obrázky s otočením a ořezem, PDF, Word, Excel, PowerPoint, video, hudba,
  kód, Markdown, složky a archivy.
- Domů s tím, na čem jsi naposledy pracoval, „Co zabírá místo“, hledání duplicit a polička na
  soubory z různých složek.
- Kopírování a přesun s průběhem, pauzou a frontou; Koš; zpět/znovu (Ctrl+Z / Ctrl+Y).
- Obrázky zmenší, převede na JPG nebo PNG a spolu s PDF spojí do jednoho PDF.
- Archivy ZIP jako složky, rozbalení a zabalení i 7Z a TAR; telefony a síťová místa; bezpečné
  vysunutí disků.
- Barevné štítky a paleta příkazů.
- Dva vzhledy: klasický a skleněný. Světlý, tmavý a vysoce kontrastní režim; čtečky obrazovky přes
  UI Automation.
- Volitelně tlačítko „Nový ▾“ v oknech Otevřít/Uložit ostatních aplikací (dialogkit).

Podrobný přehled: [docs/FEATURES.md](docs/FEATURES.md). Návrh vzhledu: [docs/DESIGN.md](docs/DESIGN.md).

## Sestavení ze zdrojů

Potřebuješ Rust (stable, toolchain `x86_64-pc-windows-msvc`) a Visual Studio Build Tools.

```powershell
cargo build --release -p fm-app
.\target\release\fm.exe
```

`scripts\build-release.ps1` sestaví všechny části (včetně 32bitového dialogkitu) do `dist\` a
`iscc installer\Soubory.iss` z nich udělá instalátor ([Inno Setup](https://jrsoftware.org/isinfo.php) 6.7).
Pokud máš repozitář v synchronizované složce (OneDrive), zkopíruj `.cargo\config.example.toml`
na `.cargo\config.toml` a nastav v něm `target-dir` mimo ni.

## Licence

Copyright © 2026 malaveselahranolka.

Soubory jsou svobodný software: můžeš je šířit a upravovat podle licence GNU General Public License
verze 3 nebo novější ([LICENSE](LICENSE)). Ikony [Phosphor](https://phosphoricons.com) a použité
knihovny jazyka Rust mají vlastní licence, viz [THIRD-PARTY-NOTICES.txt](THIRD-PARTY-NOTICES.txt).
