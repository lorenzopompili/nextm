# Changelog

Tutte le modifiche rilevanti di nextm sono annotate in questo file.

Il formato segue [Keep a Changelog](https://keepachangelog.com/it-IT/1.1.0/) e il progetto usa il
[versionamento semantico](https://semver.org/lang/it/).

## [0.2.0] - 2026-12-22

### Aggiunto
- **Architettura Unificata KISS con Sidebar Hamburger**: una sola finestra principale con voci `Processi`, `Rete` (`Connessioni`, `Feed Live`, `Interfacce & IP`), `Sistema` (`Servizi`, `Avvio`, `Dischi & SMART`, `Privacy (Mic/Cam)`, `Eventi & Crash`), `Strumenti` (`ClickPaste`, `Tieni Sveglio`, `Azioni rapide`, `Diagnostica`), `Impostazioni`, **`Cerca ovunque`** e `Info`.
- **Dettagli Processo a 7 Schede (`proc_detail_win.rs`)**: `Panoramica` (cmdline, CWD, priorità, affinità, EcoQoS, sospendi/termina albero), `PE` (parser puro Rust, ASLR/DEP/CFG, import/DLL mancanti), `Ambiente` (PEB), `Thread` (`KWAIT_REASON`), `Moduli DLL`, `Handle` (scansione asincrona) e **`Servizi & Socket`** (esplosione `svchost.exe`, chiusura TCP IPv4 e **connessioni dei processi figli / albero terminale**).
- **ClickPaste Nativo con Icona Tray Dedicata**: digitazione degli appunti come tasti reali con campi numerici editabili a mano (`ms/char`, ritardo avvio, max caratteri), modalità a capo configurabile, stop immediato **`Win+Esc` / `Esc`**, mirino Finestra→campo compatto `220×220` con Z-order walk (zero sfarfallio barra di Windows 11).
- **Cerca ovunque Inline (`Ctrl+K`)**: voce dedicata sotto `Impostazioni`, zero popup extra; cerca simultaneamente su processi, `:porte` esatte, reti/IP/DNS/MAC/SSID, file bloccati (Lock Finder `C:\...`), servizi, avvio, dischi, privacy Mic/Cam, eventi/crash e viste.
- **Rete Avanzata (`Interfacce & IP` & `Feed Live`)**: card KPI strutturate (IP pubblico Internet via `winhttp.dll` solo su richiesta, Gateway + ping, DNS + ping), separazione netta tra schede fisiche e virtuali/VPN/Tunnel (niente più `100000 Mbps` fuorvianti), `DHCP/Statico`, `MTU`, `MAC`, `Copia riepilogo` e `Copia feed` sul feed TCP/UDP live.
- **Monitoraggio Sistema & Strumenti Inline**: `Dischi & SMART` (NVMe `CreateFileW`), `Privacy (Mic/Cam)` (ConsentStore), `Eventi & Crash` (Event Log), `Tieni Sveglio (Caffeine)` con durata editabile a mano, `Azioni rapide` (Mirino, Flush DNS, Copia IP), `Diagnostica` (Spike Snapshot, Processi Lampo, Diff Installer), toggle extra per il riquadro hover e pulsanti `? Info` su ogni vista.
- **Tooltip Flottanti Nativi (`ui_hint.rs`)**: suggerimenti contestuali specifici su tutti i controlli senza `comctl32.dll`.
- **Mirino anche su `Rete → Connessioni`**: apre `Dettaglio processo` direttamente sulla scheda `Servizi & Socket`.

### Modificato
- **Aggiornamento Stack Rust e Dipendenze**: toolchain aggiornata a **Rust `1.100.1`** (Edition 2024), **`windows-sys` `0.101.0`**, **`windows-link` `0.101.0`**, **`winresource` `0.1.34`**, e `tools/xtask` allineato a `workspace.lints` / `workspace.dependencies`.
- **Menu Tasto Destro Tray**: riallineato 1:1 con la sidebar e arricchito con `Azioni rapide` (`Mirino Finestra → Dettagli`, `Mirino Finestra → Connessioni`, `ClickPaste`, `Tieni Sveglio`, `Flush DNS`, `Copia IP locale`).
- **Lingua Interfaccia**: `Auto (OS)` indica ora esplicitamente `(Auto: IT)` / `(Auto: EN)` e invalida subito la cache di `Cerca ovunque` al cambio lingua.

### Corretto
- **Hover Popup vs Menu Tasto Destro**: aggiunta la guardia `MENU_OPEN` (`MenuOpenGuard`) per impedire all'hover di sovrapporsi al menu contestuale.
- **Scrollbar Inline Trascinabile**: aggiunto supporto completo a click/drag e salto sul binario in `Feed Live` e in tutte le altre clip inline.
- **Title Bar e `X` Standard Windows 11**: rimosso `WS_EX_TOOLWINDOW` da `Dettaglio processo`.
- **Overlap `EDIT` su `? Info` & Deduplica `dwmapi.dll`**: riposizionamento controllato dei campi editabili con `SWP_NOCOPYBITS` e rimosse le copie duplicate di `apply_dwm_styling` in `hover.rs` e `inspect_win.rs`.
- **Hardening Import & Dimensione**: rimossa `HashMap` in `proc_detail_win.rs` (sostituita con BFS su `Vec`) mantenendo esattamente le **15 DLL statiche di sistema** (zero `bcryptprimitives.dll`).

## [0.1.9] - 2026-12-22

### Corretto
- **Crash per Rientranza `RefCell` nella Finestra di Ispezione (`inspect_win.rs`)**: eliminate tutte le chiamate bloccanti `STATE.borrow()` / `STATE.borrow_mut()` in favore di helper rientranza-sicuri (`with_state`, `with_state_mut`, `try_borrow_mut`). Spostate fuori dai borrow mutabili le invocazioni Win32 sincrone che generano messaggi rientranti (`SetWindowTextW` su doppio clic che scatenava `WM_COMMAND`/`EN_CHANGE`, `ShowWindow` della casella di ricerca e su `VK_ESCAPE`, `SetWindowPos` di `search_edit` con caching delle coordinate in `search_edit_rect`, `SendMessageW(WM_SETFONT)` e `SetWindowPos` su cambio DPI).
- **Prevenzione Panic su Viewport Compatto (`scrollbar_thumb_height`)**: sostituiti tutti e tre i `.clamp(...)` del cursore scrollbar con la funzione sicura `scrollbar_thumb_height`, che garantisce `min <= max` anche quando la finestra viene ridotta a un'altezza inferiore al minimo dello thumb.
- **Chiusura Asincrona Sicura su `After::Exit` (`app.rs`)**: sostituita la `DestroyWindow(hwnd)` sincrona con `PostMessageW(hwnd, MSG_EXIT, 0, 0)` per evitare di distruggere `InspectWindow` mentre `inspect_wndproc` è ancora attivo sullo stack.
- **Robustezza Rientranza Finestra Hover (`hover.rs`)**: convertiti i borrow di `CURRENT_DATA` e `HOVER_FONTS` in `try_borrow_mut` in `hover_wndproc`, `hide`, `apply_snapshot_on_monitor`, `drop` e `paint_hover`.

## [0.1.8] - 2026-11-30

### Corretto
- **Adattamento Per-Monitor DPI della Finestra Hover su Cambi Schermo/Primario**: risolto il bug per cui collegando un monitor esterno (docking), cambiando lo schermo primario o passando tra monitor a risoluzione/DPI diversi (es. portatile al 150–200% e monitor esterno al 100%), la card popup risultava sproporzionata o fuori scala. Il DPI effettivo e l'area di lavoro (`rcWork`) vengono ora interrogati dinamicamente dal monitor sotto il cursore tramite `MonitorFromPoint` e `GetDpiForMonitor` (`shcore.dll` caricata dinamicamente con `FreeLibrary`), gestendo anche `WM_DPICHANGED`, `WM_DISPLAYCHANGE`, `SPI_SETLOGICALDPIOVERRIDE` / `SPI_SETWORKAREA` e il timer di assestamento `TIMER_DISPLAY_SETTLE`.
- **Prevenzione Sforamento Schermo (`compute_layout_in_work`)**: aggiunta la cascata adattiva del riquadro hover rispetto ai margini dell'area utile (`rcWork`) dello schermo corrente (1 colonna standard, poi 2 colonne bilanciate con separatore verticale, modalità compatta e clamp rigoroso finale con clipping GDI per colonna). Il riquadro non esce più dallo schermo verticale/orizzontale né scavalca monitor adiacenti.
- **Gestione Multi-Monitor e DPI su Finestra di Ispezione**: sostituito `SPI_GETWORKAREA` con `monitor_for_window` in `InspectWindow`, aggiunto il ridimensionamento automatico su `cur_w > work_w || cur_h > work_h` e `WM_DISPLAYCHANGE`, clamp su `WM_DPICHANGED` / `WM_GETMINMAXINFO` e correzione del `.clamp` su schermi compatti.

## [0.1.7] - 2026-11-18

### Aggiunto
- **Nuova Scheda App di avvio (`Startup Apps`)**: aggiunta nella Finestra Unificata di Ispezione la scheda dedicata alla gestione delle applicazioni all'avvio di Windows, posizionata tra *Servizi Windows* e *Impostazioni* (`6` schede totali, supporto IT/EN completo).
- **Scansione Completa Fonti di Avvio Windows 11**: rilevamento delle voci configurate in `HKCU\Run`, `HKLM\Run` (viste Registro 64-bit e 32-bit WOW64), cartelle *Esecuzione automatica* utente e comune (inclusa la risoluzione dei collegamenti `.lnk` MS-SHLLINK in puro Rust) e task di avvio delle app Store / MSIX (`SystemAppData` + `AppxManifest.xml` con risoluzione delle stringhe `ms-resource:` tramite `shlwapi.dll` caricata dinamicamente).
- **Risoluzione Metadati e Stato `StartupApproved`**: estrazione dinamica di descrizione/autore tramite `version.dll` e lettura/scrittura dello stato di abilitazione nel formato binario a 12 byte `StartupApproved` (incluso timestamp `FILETIME`) e `DWORD State` per pacchetti Store, riconoscendo le policy di sistema (`EnabledByPolicy` / `DisabledByPolicy`).
- **Azioni Dirette e Navigazione**: filtro testuale in tempo reale, ordinamento su tutte e 5 le colonne (*Nome*, *Autore*, *Origine*, *Stato*, *Comando*), persistenza della selezione per identità logica della voce, pulsanti e menu contestuale con **Abilita / Disabilita** (anche da `Barra spaziatrice`), **Apri percorso file** (anche su doppio clic) e **Copia comando**, mantenendo invariate le 15 DLL statiche di sistema e il budget binario.

## [0.1.6] - 2026-10-26

### Corretto
- **Visualizzazione su Schermi Notebook High-DPI**: risolto il problema di rendering per cui aprendo la finestra di ispezione su display ad alta densità di pixel (scaling 125%, 150%, 175%, 200%) la finestra appariva minuscola, stretta e con elementi disallineati. La finestra è ora pienamente DPI-aware per-monitor v2: si apre e si centra con dimensioni logiche proporzionate al monitor attivo (`~1040x700` px scalati).
- **Riorganizzazione Automatica del Layout su Ridimensionamento**: le tabelle dei processi, dei socket e dei servizi ridistribuiscono ora dinamicamente e proporzionalmente lo spazio extra disponibile quando la finestra viene allargata dall'utente. La colonna "Nome processo" e la colonna "Associazioni" assorbono la quota maggiore della larghezza extra senza troncare testi o lasciare spazi vuoti a destra.
- **Doppio Clic sull'Header per Reset Layout**: implementato il ripristino istantaneo delle larghezze ottimali delle colonne con un doppio clic su qualsiasi separatore dell'header.
- **Dimensioni Minime di Tracking (`WM_GETMINMAXINFO`)**: aggiunto il gestore di sistema per impedire il restringimento della finestra al di sotto di una dimensione confortevole (`780x480` px logici scalati al DPI).
- **Hit-Testing e Layout Reattivo delle Impostazioni**: introdotta la struttura unificata `SettingsLayout` che sincronizza al pixel il disegno delle tre card e il click del mouse su toggle e stepper su qualsiasi risoluzione, dimensione finestra e fattore di scala DPI.
- **Layout Reattivo e Spaziatura DPI della Scheda Info / About**: eliminata la compressione e la sovrapposizione visiva dei testi e delle card informative sui notebook ad alto DPI grazie alla nuova struttura `InfoLayout`. La sezione hero (icona scalata, titolo, sottotitolo, autore con link, repo GitHub e badge permessi), il controllo aggiornamenti e le tre card informative (Stato Sistema, Sicurezza & Kernel, Comandi Rapidi) calcolano ora spaziature, altezze e interlinee proporzionali al DPI e all'altezza della finestra, con cursori a manina (`IDC_HAND`) e hit-testing immediato per tutti i link.

## [0.1.5] - 2026-10-09

### Corretto
- **Avvio Esclusivo in Tray Icon (Silenzioso al Riavvio)**: risolto il problema per cui al riavvio del PC o a fronte di attivazioni esterne compariva inaspettatamente la finestra di ispezione a schermo come se si fosse cliccato sull'eseguibile.
- **Rimozione Apertura Finestra su `MSG_ACTIVATE`**: la ricezione del messaggio di istanza singola ri-sincronizza e aggiorna unicamente le icone nell'area di notifica (system tray), senza mai invocare `show_inspect()`. L'apertura della finestra di ispezione avviene esclusivamente su interazione diretta dell'utente sulle icone nella barra delle applicazioni (click, doppio click o menu).
- **Deduplicazione Configurazione Autostart**: se l'avvio come amministratore con Utilità di Pianificazione (`schtasks`) è attivo, all'avvio dell'applicazione viene rimossa automaticamente l'eventuale chiave ridondante `Run` in `HKCU`, prevenendo lanci concorrenti duplicati al logon di Windows.
- **Avvio Amministratore Silenzioso**: il riavvio elevato (`--admin-restart`) parte direttamente e unicamente nell'area di notifica di Windows.

## [0.1.4] - 2026-10-06

### Corretto
- **Ridimensionamento Dinamico e Ancoraggio Fluido del Riquadro Hover**: risolto definitivamente il disallineamento per cui l'espansione del riquadro informativo (ad es. all'arrivo dei top process o delle velocità disco) richiedeva di allontanare e riavvicinare il mouse. `refresh_if_visible` calcola ora in tempo reale `calculate_dimensions` e `calculate_position`, invocando `SetWindowPos` senza perdere il focus (`SWP_NOACTIVATE`) e mantenendo l'ancoraggio fluido verso l'alto sopra la barra delle applicazioni.
- **Risoluzione Leak Handle DWM**: aggiunto `FreeLibrary(dwm)` in `apply_dwm_styling` e memorizzato lo stato `is_dark` nella struttura della finestra hover, prevenendo caricamenti ripetuti e perdite di riferimenti del modulo `dwmapi.dll`.
- **Pre-riscaldamento Immediato dei Campionatori**: `TopProcessTracker` e `DiskSpeedSampler` vengono pre-riscaldati all'avvio in `App::new()`, rendendo disponibili le metriche e i delta fin dal primissimo passaggio del mouse.

### Migliorato
- **Grafici Sparkline Più Alti con Indicatori Min / Med / Max**: altezza delle sparkline nel riquadro hover portata a 30 px con linea guida mediana tratteggiata al 50%, bordo di contrasto a 1 px e nuova riga di riepilogo statistico testuale con valori estremi e medi (`min: X% · med: Y% · max: Z%`).
- **Ottimizzazione Prestazioni e Consumo CPU a Regime**:
  - Eliminata l'allocazione dinamica di centinaia di stringhe `to_lowercase()` al secondo in `TopProcessTracker`, aggregando i processi sul posto con confronto ASCII case-insensitive.
  - Sostituito il ciclo continuo di caricamento/scaricamento libreria in `power::check_cpu_throttling()` con caching thread-safe `OnceLock` del puntatore `CallNtPowerInformation` e buffer a stack per macchine fino a 64 core logici (zero allocazioni heap).
  - Introdotto caching del nome GPU per LUID in `GpuMetricsSampler`, evitando interrogazioni ridondanti al registro di sistema a ogni secondo.
  - Implementato `release_memory()` su `InspectEngine` e `InspectState` alla chiusura e all'occultamento della finestra di ispezione, restituendo all'istante la memoria del set di lavoro al sistema operativo.

## [0.1.3] - 2026-10-06

### Modificato
- **Allargamento Riquadro Hover**: la larghezza del riquadro informativo popup è stata portata a 480 px in presenza di dischi montati, garantendo spazio generoso affinché le velocità di lettura/scrittura e lo spazio occupato non vengano mai troncati o tagliati.
- **Stabilizzazione del Refresh I/O Disco**: introdotto intervallo minimo di 750 ms e caching dei campioni in `DiskSpeedSampler`, eliminando sfarfallii, spike rumorosi e variazioni repentine della formattazione.
- **Layout Costante Velocità Disco**: gli indicatori `[↓ X MB/s ↑ Y MB/s]` nel riquadro hover mantengono un layout e una formattazione stabili anche quando i tassi sono a zero (`0 B/s`), evitando contrazioni e scatti del testo.
- **Ottimizzazione Eventi Hover Tray**: le chiamate di ridisegno e ricalcolo durante il movimento del mouse (`WM_MOUSEMOVE`) sono ora subordinate al cambio effettivo di icona/ancora, prevenendo flood di aggiornamenti inutili a frequenza troppo elevata.

## [0.1.2] - 2026-10-06

### Aggiunto
- **Icona Carico GPU % nella Barra di Sistema (Tray)**:
  - Nuova icona dedicata al monitoraggio percentuale di utilizzo della scheda video GPU (separata e indipendente dall'icona temperatura GPU).
  - Glifo hardware dedicato, soglie cromatiche dinamiche (Normale, Warning ad alto carico, Saturo/Rosso) e toggle di attivazione nelle Impostazioni.
- **Velocità I/O Dischi in Tempo Reale (Read & Write MB/s)**:
  - Campionatore continuo del throughput di lettura e scrittura per tutte le unità montate (interne NVMe/SATA ed esterne USB) tramite `IOCTL_DISK_PERFORMANCE` (richiede zero privilegi elevati).
  - Visualizzazione nel riquadro hover popup dei tassi istantanei per ogni disco attivo (`[↓ X.X MB/s  ↑ Y.Y MB/s]`).
- **Rilevamento Thermal & Power Throttling della CPU**:
  - Interrogazione continua dello stato energetico e di clock tramite `CallNtPowerInformation` caricata dinamicamente da `powrprof.dll` (0 nuove dipendenze statiche nel PE).
  - Rilevamento di strozzature di frequenza per limiti termici/elettrici o limiti BIOS, visualizzato con il banner ambra `⚠️ THERMAL / POWER THROTTLING ATTIVO` nel riquadro hover.
- **Quick Kill per Finestre e Applicazioni Bloccate**:
  - Scansione delle finestre di primo livello con `IsHungAppWindow`.
  - Banner rosso pillola `⚠️ [Nome] [Termina subito]` nell'intestazione della finestra Ispeziona con chiusura forzata istantanea a 1 click.
  - Evidenziazione in rosso dei processi bloccati con badge `[⚠️ Non risponde]` nella lista processi e filtro rapido con `hung` o `bloccato`.
- **Memory Leak Hunter**:
  - Tracciamento della memoria Working Set per processo su finestra mobile.
  - Identificazione automatica di crescita monotonica prolungata ($\ge 15\text{ MB}$) con badge giallo `[⚠️ Leak +X MB]` e filtro rapido `leak:` o `leak`.
- **Classificazione Geo-IP Scope & Lookup WHOIS (ipinfo.io)**:
  - Classificazione degli indirizzi IP remoti dei socket di rete in `Loopback`, `LAN`, `CGNAT`, `Link-Local`, `Multicast` e `WAN`.
  - Evidenziazione in giallo e badge `[WAN]` per le connessioni verso Internet pubblico.
  - Voce di menu contestuale **🌐 Cerca WHOIS / Geo-IP (ipinfo.io)** che apre direttamente il browser con dettagli geografici e ASN.
- **Registratore Telemetria Blackbox Flight Recorder**:
  - Flight recorder leggero che scrive ogni 2 secondi la telemetria completa di sistema (CPU, RAM, Rete up/down, GPU %, temperature, top processi) in formato CSV circolare con rotazione a 5 MB in `%LOCALAPPDATA%\nextm\blackbox\nextm_blackbox.csv`.
  - Toggle di abilitazione e pulsante "📁 Apri cartella Blackbox (CSV)" nella scheda Impostazioni.
- **Configurazione Top Processi & Allarmi con Soglie Parametrizzabili**:
  - Selettori continui con pulsanti stepper per impostare liberamente il numero N di processi Top CPU, RAM e Rete (da 1 a 25).
  - Stepper per le percentuali critiche degli avvisi proattivi tray per CPU (1..=100%), RAM (1..=100%) e Spazio Disco (1..=100%).
- **Tracciamento Stabile della Selezione**:
  - La selezione nelle schede Processi, Sockets e Servizi è ora ancorata all'identità logica della riga (PID, chiave socket, nome servizio) anziché all'indice numerico visivo, impedendo la perdita della selezione durante il riordinamento automatico continuo per carico.
- **Spazio dischi montati su hover**:
  - Scansione dinamica e live di tutte le unità disco montate (SSD, HDD, chiavette e dischi esterni USB) tramite `GetLogicalDrives` e `GetDiskFreeSpaceExW`.
  - Visualizzazione nel riquadro popup hover di: lettera unità, percentuale occupata, barra progressiva grafica, spazio occupato e spazio rimanente in formato chiaro (TB, GB, MB).
- **Collegamenti ipertestuali e versione dinamica**:
  - Versione dinamica automatica sincronizzata da `env!("CARGO_PKG_VERSION")` nella scheda Informazioni.
  - Hyperlink con cursore a manina (`IDC_HAND`) per contatto autore via email (`mailto:lorenzo.pompili@gmail.com`) e pagina GitHub (`https://github.com/lorenzopompili/nextm`).

### Corretto
- **Risolto bug di sfarfallio e oscillazione verticale (jitter) del riquadro hover**:
  - Implementata cache di campionamento a 1000 ms per i processi più pesanti, eliminando i ricalcoli ridondanti a 50 Hz durante il tracking del puntatore del mouse.
  - Ottimizzato il calcolo delle coordinate con clamping stabile ai bordi dello schermo e limitazione delle righe a un massimo di 5 processi top + riepilogo per prevenire overflow dell'area visibile.

## [0.1.1] - 2026-10-02

### Aggiunto (milestone M4: Finestra Unificata di Ispezione, Impostazioni integrate, Installer Inno Setup e Ottimizzazioni GDI)

- **Finestra Unificata di Ispezione di Sistema ("Il Grande Passo")**:
  - Apertura istantanea al clic sinistro o doppio clic su qualsiasi icona di `nextm` nella barra delle applicazioni.
  - Interfaccia fluida nativa con doppio buffer GDI senza sfarfallio, angoli arrotondati DWM e supporto dark/light mode.
  - **Scheda Processi (Task Manager)**:
    - Scansione ad altissima efficienza via `NtQuerySystemInformation(SystemProcessInformation)`.
    - Modalità raggruppata ad albero (per nome eseguibile) o visualizzazione piatta dei singoli PID.
    - Espansione/chiusura gruppi tramite tastiera (frecce destra/sinistra), clic su spunta o doppio clic.
    - Metriche complete per processo: CPU %, Working Set, Memoria Privata (commit), Thread, numero Socket e riepilogo Servizi ospitati.
    - Ricerca e filtro in tempo reale zero-allocazioni ASCII (per nome processo, PID o servizi).
    - Ordinamento su tutte le colonne (ascendente/discendente).
    - Terminazione forzata sicura del processo selezionato (`kill_process`).
  - **Scheda Connessioni di Rete (stile TCPView)**:
    - Scansione estesa tabelle TCP e UDP (IPv4 e IPv6) via `iphlpapi.dll` dinamica (zero import statici).
    - Correlazione automatica O(1) a processo host, PID, porte locali/remote, protocollo e stato TCP.
    - Raggruppamento per processo e chiusura forzata connessioni TCP IPv4 attive.
  - **Scheda Servizi Windows**:
    - Scansione del Service Control Manager (`advapi32.dll`) con associazione diretta ai processi host (es. `svchost.exe`).
    - Visualizzazione stato servizio (In esecuzione, Arrestato, In avvio, ecc.).
    - Azioni di avvio (`start_service`) e arresto (`stop_service`) dei servizi selezionati.
  - **Scheda Impostazioni Applicazione**:
    - Spostamento di tutta la configurazione prima dispersa nel menu contestuale destro in un'interfaccia a schede moderne ordinate a 3 card:
      - **Metriche & Icone**: attivazione singola o multipla di CPU, RAM, Rete, ACPI, GPU, Disco; scelta stile icone (Solo numeri ad alta leggibilità vs Icona pixel-art tematica + numero); formato rete (Bit/s vs Byte/s); selezione lingua interfaccia (**Auto OS**, **Italiano**, **English**) con cambio dinamico a runtime.
      - **Calcolo & Prestazioni**: modalità CPU (Standard vs Utilità PDH); dettaglio core logici al passaggio del mouse; monitoraggio core saturo; intervallo di campionamento (1s, 2s, 5s); modalità risparmio energetico EcoQoS.
      - **Avvio Automatico & Privilegi**: avvio all'accesso utente (registro `Run`); avvio con privilegi massimi via Utilità di Pianificazione (`schtasks /rl highest`); pulsante "🛡️ Riavvia come Amministratore" on-demand; collegamento diretto alle impostazioni barra di Windows 11; indicatore storage impostazioni (registro HKCU vs portable `nextm.ini`).
  - **Scheda Informazioni**:
    - Logo vettoriale renderizzato ad alta risoluzione (96x96 px), badge privilegi (Admin vs Utente standard), attribuzione autore (**Lorenzo Pompili**), specifiche architetturali e licenze.
- **Riorganizzazione Menu Contestuale Destro**:
  - Menu destro snellito, essenziale ed elegante (Apri ispezione / Impostazioni, Esci).
- **Gestione Privilegi Elevati e UAC Restart**:
  - Funzione `restart_as_admin` affidabile: release atomico del mutex di istanza singola prima della chiusura del processo genitore, consentendo alla nuova istanza elevata di avviarsi istantaneamente senza conflitti o blocchi.
  - Abilitazione automatica di `SeDebugPrivilege` nel token del processo se avviato con privilegi di amministratore.
  - Integrazione con l'Utilità di Pianificazione di Windows per avvio automatico all'accesso con privilegi massimi (`/rl highest`) senza prompt UAC all'accensione del PC.
- **Installer Windows Inno Setup Bilingue & Uninstaller a Pulizia Millimetrica**:
  - Dialogo iniziale di selezione lingua (Italiano / English) con messaggi personalizzati localizzati.
  - Generazione automatizzata dell'installer con `cargo xtask dist` (`nextm-setup-v0.1.0.exe`).
  - Modalità user-mode predefinita (senza UAC in `%LocalAppData%\Programs\nextm`) con override facoltativo per tutti gli utenti (`Program Files`).
  - Selezione opzionale di icona sul desktop e nel menu Start di Windows.
  - Task di installazione per avvio automatico con Windows.
  - Disinstallatore con pulizia al 100%: arresto dei processi attivi via `taskkill`, rimozione attività pianificata via `schtasks`, cancellazione file portable locali (`nextm.ini`), cartelle e rimozione completa delle chiavi di registro utente `HKCU\Software\nextm`.
- **Ottimizzazioni Prestazionali & Correzioni Win32 Handle**:
  - **GDI Font Caching**: introdotte le strutture RAII `InspectFonts` e `HoverFonts` che mantengono in cache tutti i font GDI (`HFONT`) per la finestra di ispezione e per il riquadro hover, azzerando le continue chiamate `CreateFontW`/`DeleteObject` a ogni movimento del mouse o frame di repaint.
  - **Supporto Per-Monitor DPI V2**: rilevamento del DPI nativo all'apertura (`dpi_of(hwnd)`) e gestione del messaggio `WM_DPICHANGED` (`0x02E0`) con ridimensionamento finestra, ri-rasterizzazione font e aggiornamento font della casella di ricerca (`WM_SETFONT`).
  - **Risolto Double-Close su Mutex**: corretto `SingleInstance::drop` con swap atomico su puntatore nullo prima di `CloseHandle`.
  - **Bilanciamento handle DLL**: bilanciate le chiamate `LoadLibraryExW` con `FreeLibrary` in `darkmenu.rs`.
  - **Confronti ASCII Zero-Allocazioni**: implementati `cmp_ignore_ascii_case`, `contains_ignore_ascii_case` e `pid_contains`.
  - **Eliminato import statico `bcryptprimitives.dll`**: migrata la correlazione interna di `InspectEngine` da `HashMap` standard a `BTreeMap`.

### Aggiunto (milestone M3: temperature ACPI, GPU, disco e dettaglio CPU per-core al passaggio del mouse)

- **Temperature hardware a zero driver e zero privilegi di amministratore**:
  - **CPU / Scheda madre (ACPI)**: lettura delle zone termiche ACPI tramite PerfLib V2 (`advapi32.dll` caricata solo su attivazione). Rilevamento automatico dei sensori fissi/fittizi e riconoscimento della temperatura CPU dall'Embedded Controller su hardware validato (es. Lenovo).
  - **GPU**: lettura della temperatura della scheda grafica (discreta o integrata) tramite interfaccia kernel DirectX D3DKMT (`D3DKMTQueryAdapterInfo` query 62 `D3DKMT_ADAPTER_PERFDATA` su `gdi32.dll` on-demand). Cadenza lenta a 5 secondi e selezione GPU multi-scheda via menu.
  - **Disco / SSD (NVMe / SATA)**: lettura temperatura e classificazione del supporto ("SSD NVMe", "SSD" o "Disco") tramite `IOCTL_STORAGE_QUERY_PROPERTY` (proprietà 52) con handle senza privilegi (`FILE_READ_ATTRIBUTES` / accesso 0). Cadenza lenta a 60 secondi.
- **Finestra hover ricca ("riquadro") al passaggio del mouse**:
  - Finestra nativa senza attivazione di focus (`WS_EX_NOACTIVATE`), angoli arrotondati DWM e tema scuro/chiaro automatico, doppio buffer GDI senza sfarfallio.
  - Caratteri compatti a 9pt uniformati alla scala del dettaglio core (`C0: 12% ...`) e dimensioni del riquadro snellite.
  - Mostra istantaneamente e simultaneamente **tutte** le metriche attive: CPU, processo saturo, RAM (con GB usati/totali), Rete (download/upload e nome scheda) e Temperature (CPU ACPI, GPU con modello, Disco SSD).
  - Soppressione del tooltip standard di Explorer: appare esclusivamente il nuovo riquadro ricco senza doppie finestre sovrapposte.
- **Dettaglio CPU singoli core verticale e continuo**:
  - Campionamento fisso e continuo quando l'opzione è attiva (senza decadere o resettarsi dopo pochi secondi).
  - Visualizzazione a griglia verticale su più colonne (es. 3 colonne da 8 righe per CPU da 24 core), con font monospazio e colorazione in ambra per core con carico >= 90%.
- **Icone della tray con mini-icone tematiche (stile FontAwesome)**:
  - Cifre numeriche compatte ad alta definizione (`FontKind::Small`) posizionate nella metà inferiore dell'icona.
  - Mini-icona pixel-art dedicata nella metà superiore per riconoscere ogni metrica a colpo d'occhio:
    - **CPU**: microchip con pin e die centrale (`CPU_SYMBOL`, stile `fa-microchip`), con eventuale barra di saturazione in basso.
    - **RAM**: modulo di memoria DIMM con chip e tacca di inserzione (`RAM_SYMBOL`, stile `fa-memory`).
    - **Temp CPU / ACPI**: termometro con bulbo e colonna graduata (`TEMP_ACPI_SYMBOL`, stile `fa-temperature-half`).
    - **Temp GPU**: scheda video con doppia ventola di dissipazione e slot PCIe (`TEMP_GPU_SYMBOL`).
    - **Temp Disco / SSD**: involucro storage con piastra e LED di attività (`TEMP_DISK_SYMBOL`, stile `fa-hdd`).
- **Menu contestuale persistente per selezioni multiple**:
  - Cliccando su spunte di attivazione metriche, icone o opzioni, il menu resta aperto e aggiorna lo stato visivo delle voci in tempo reale, evitando di doverlo riaprire ripetutamente.
- **Schema impostazioni v3**: memorizzazione di `CpuPerCoreHover`, `GpuLuid`, e bitmask `METRIC_TEMP_*` e `ICON_TEMP_*`.

### Aggiunto (milestone M2: RAM, rete, utilità CPU, core saturo, icone multiple)

- Icona della **RAM** nella tray: percentuale di memoria fisica usata, livello di allarme (ambra dal 70%, rosso dal 90% con isteresi), memoria usata e totale in GiB nel tooltip.
- Icona della **Rete** nella tray: velocità di download e upload su due righe compatte con unità automatiche (B/s, K/s, M/s, G/s o b/s, k/s, m/s, g/s); selezione interfaccia (somma, automatica o specifica da menu con elenco dinamico delle schede attive da `GetIfTable2`).
- Misura dell'**Utilità CPU** opzionale tramite contatori di sistema/PDH (`Processor Utility`), allineata al 100% di Task Manager con frequenza nominale o turbo.
- Rilevamento del **Core Saturo**: monitoraggio dei singoli thread tramite scansione efficiente `NtQuerySystemInformation(SystemProcessInformation)` con allocazione e liberazione su soglia (`gate_percent` = 100 / N core). Mostra una barra di stato sotto la percentuale CPU (da 1 a 4 segmenti) e indica il processo responsabile nel tooltip. Modalità configurabile: Sempre, Al passaggio del mouse, Spento.
- Gestione di **icone multiple** nella tray (CPU, RAM, Rete attivabili singolarmente o in combinazione) e icona neutra statica (tachimetro) se tutte le metriche sono spente ma nextm resta in esecuzione.
- Tooltip composito multi-riga con tutte le metriche attive in italiano e inglese.
- Schema impostazioni v2 con bitmask `Metrics` e `Icons`, selezione interfaccia di rete persistente tramite LUID, unità bit/byte, modalità CPU e saturazione.

### Aggiunto (milestone M1: fondamenta e icona della CPU)

- Icona della **CPU** nella tray, con cifre a pixel disegnate a mano per 16, 20, 24, 28 e 32 px e raddoppiate oltre
  il 200% di scala; colore per livello (ambra dal 70%, rosso dal 90% con isteresi); tema chiaro, scuro e alto
  contrasto.
- Lettura della CPU con `SystemPerformanceInformation`: stessi valori di `GetSystemTimes` (scarto medio 0,16 punti)
  con circa 8 volte meno cambi di contesto, senza far girare il thread su tutti i core. Supporta più gruppi di
  processori; ripiego automatico sulla lettura per processore.
- Media degli ultimi 3 campioni e isteresi di 1 punto sul numero mostrato: l'icona non si ridisegna per il rumore.
- Tooltip aggiornato insieme all'icona e al passaggio del mouse.
- Menu: intervallo (1/2/5 s), risparmio energia (pausa a schermo spento, più lento col risparmio energia, EcoQoS),
  avvio con Windows, "Mostra sempre l'icona…", informazioni, esci. Menu scuro con il tema scuro.
- Impostazioni nel registro (`HKCU\Software\nextm`) oppure, in **modalità portable**, nel file `nextm.ini` accanto
  all'eseguibile.
- Notifica al primo avvio (riproposta al massimo 2 volte finché non viene cliccata) che apre le Impostazioni per
  rendere visibile l'icona.
- Istanza singola; una seconda istanza fa comparire una notifica nella prima.
- Riga di comando: `--version`, `--diagnose`, `--quit`.
- Robustezza: riavvio di Explorer, cambio di DPI e di tema, sospensione e ripresa, schermo spento.
- Strumento `xtask`: controllo degli import dell'eseguibile (costo zero, niente DLL caricate da altre cartelle),
  tetto "a cricchetto" sulla dimensione, `bench` delle risorse usate.
- CI su GitHub Actions per x64 e ARM64.
- Documentazione: README, CONTRIBUTING, SECURITY, licenze MIT e Apache 2.0.
