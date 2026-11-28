# Agest Desktop

Aplicación de escritorio del TPV de ASoft. Envuelve la aplicación web [apptpv.asoft.es](https://apptpv.asoft.es) en una ventana nativa con impresión directa de tickets y comandas.

Desde la 2.0 está hecha con [Tauri 2](https://tauri.app) (Rust) en lugar de Electron: usa el WebView2 del sistema (el motor de Edge, que ya viene con Windows 10/11) en vez de llevar un Chromium propio.

| | Electron (1.x) | Tauri (2.x) |
|---|---|---|
| Instalador | ~100 MB | 3,9 MB (+ WebView2 si falta) |
| Navegador | Chromium propio en cada TPV | WebView2 compartido con Windows |
| Memoria y arranque | proceso de Node + Chromium | proceso nativo en Rust + WebView2 |

## Características

- Misma API para el TPV web (`window.electron`), así que la web funciona igual con las dos versiones.
- Impresión directa de tickets y comandas por la impresora configurada, al ancho del rollo.
- Pantalla de carga local, vigilancia de carga y pantalla de error con "Reintentar".
- Pantalla completa, instancia única, sin menú contextual ni zoom táctil accidental.
- Actualización desde **Ajustes > General > Aplicación de escritorio**.
- Al pasar de la 1.x recupera los ajustes guardados (impresoras, papel, sesión).
- Log del proceso principal en Ajustes y en `%LOCALAPPDATA%\es.asoft.tpv\logs\tpv.log`.

## Requisitos para desarrollar

- [Rust](https://rustup.rs) estable
- Node.js >= 18 (solo para la CLI de Tauri)
- Windows: WebView2 (ya viene con Windows 10/11)
- Linux: `libwebkit2gtk-4.1-dev librsvg2-dev`

```bash
npm install
npm start          # tauri dev
npm run build      # instalador en src-tauri/target/release/bundle/
```

## Impresión

El TPV llama a `window.electron.printTicket(data, options)` con las líneas del ticket (HTML) y las opciones de siempre (`printerName`, `silent`, `preview`, `pageSize`, `copies`). La aplicación:

1. Maqueta el ticket en una ventana oculta al ancho del rollo en píxeles (80 mm → 302 px, 58 mm → 219 px, como hacía electron-pos-printer) y con los mismos estilos de base.
2. Espera a que carguen imágenes y fuentes y mide el alto del ticket.
3. **Decide el papel.** Si la impresora declara un formulario del ancho del rollo (en Windows, `DeviceCapabilitiesW`), se pide ese formulario tal cual: es papel que el driver conoce y no sustituye por A4. Si no declara ninguno, se manda el ancho del rollo por el alto del ticket.
4. Imprime con `ICoreWebView2_16::Print` (Windows) o `WebKitPrintOperation` (Linux), sin diálogo, y resuelve cuando el trabajo está en la cola de impresión. Si el sistema no confirma en 45 s responde `[TimedOutError]`, que el TPV trata como "no confirmado" sin reimprimir.

Los saltos de página forzados del HTML del ticket se anulan: cada impresión es un solo documento y solo añadían una página en blanco (papel tirado en un rollo).

La ventana de impresión se reutiliza entre impresiones y se cierra sola tras dos minutos sin imprimir, para devolver la memoria en equipos justos.

### Autoprueba

```bash
asoft-tpv --selftest "Nombre impresora" [--selftest-comanda "Otra"] [--selftest-out informe.json]
```

Imprime un ticket de venta (80 mm) y una comanda (58 mm), generados con el mismo código del TPV web, por el mismo camino que el TPV, y sale con código 0 si los dos llegaron a la cola. La CI la ejecuta en cada push:

- **Linux:** impresora CUPS-PDF bajo Xvfb.
- **Windows:** impresoras con el driver *Microsoft Print To PDF* volcando a fichero (`scripts/print-selftest.ps1`), es decir, la cola de impresión real de Windows.

Y comprueba el PDF que recibe la impresora (`scripts/check-pdf.py`): una página con el ticket (la pinta en el log) y, donde el driver lo permite, el tamaño exacto:

- En Linux, CUPS acepta el ancho del rollo: 80 mm y 58 mm exactos.
- En Windows, el driver PDF declara A5 y no tiene formularios de rollo: pedir 148 mm da exactamente A5 (el mecanismo de los formularios funciona), y pedir 80 mm lo sustituye por Letter con el ticket encogido y centrado. Eso último es lo que hace cualquier driver sin formulario del ancho del rollo, y es el motivo de elegir el formulario: las térmicas (Epson, Star, POS-80 genéricas...) declaran el suyo (p. ej. "Roll Paper 80 x 297 mm").

## Publicar una versión

Las releases se compilan solas en GitHub Actions al publicar una etiqueta:

```bash
git tag v2.0.1
git push origin v2.0.1
```

La Action pone la versión de la etiqueta, compila el instalador NSIS, **ejecuta la autoprueba de impresión** (si falla no se publica nada) y abre la release con el `.exe` adjunto.

## Paso de la 1.x (Electron) a la 2.x (Tauri)

- El actualizador de la 1.x espera un instalador de Squirrel y con el de NSIS se quedaría colgado, así que el TPV web no lo usa con la 1.x (solo usa el de la 2.x, `window.electron.__tauri`) y ofrece la descarga manual. La primera vez hay que instalar la 2.x a mano.
- La 2.x se instala por usuario, sin permisos de administrador, y crea sus propios accesos directos. La 1.x se puede desinstalar después desde "Aplicaciones instaladas".
- Al primer arranque, la 2.x lee el `localStorage` que guardó la 1.x (`%APPDATA%\Asoft TPV\Partitions\tpv`) y copia al TPV lo que no exista ya: impresora de tickets y de comandas, tamaños de papel, sesión, tienda...
- A partir de la 2.x las actualizaciones vuelven a ser desde el propio TPV: descarga, "Instalar" y "Reiniciar"; al reiniciar se instala en silencio y vuelve a abrirse.

## Estructura

```
agest-desktop/
├── ui/                       # Pantalla de carga/error y autoprueba (locales)
├── src-tauri/
│   ├── src/
│   │   ├── lib.rs            # Arranque, ventana, vigilancia de carga
│   │   ├── bridge.js         # window.electron para el TPV web
│   │   ├── printing/         # Impresión (papel, Windows, Linux)
│   │   ├── updater.rs        # Actualización desde GitHub Releases
│   │   ├── migrate.rs        # Ajustes de la versión de Electron
│   │   ├── webview2.rs       # Ajustes de WebView2
│   │   └── logs.rs           # Log del proceso principal
│   ├── capabilities/         # Qué puede llamar cada ventana
│   └── tauri.conf.json
└── scripts/                  # Autoprueba de impresión en la CI
```

## Licencia

MIT - [ASoft SL](mailto:info@asoft.es)
