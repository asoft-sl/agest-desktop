//! El papel del ticket.
//!
//! El TPV manda el ancho del rollo tal cual (`'80mm'`, `'58mm'`). Un ancho solo
//! no es un papel: si se le pide a la impresora "80 mm de ancho por lo que mida
//! el ticket", es una medida que no corresponde a ningún formulario del driver,
//! y los drivers de rollo la sustituyen por su papel por defecto (normalmente
//! A4). El ticket sale encogido y centrado sobre el rollo.
//!
//! Por eso, antes de imprimir se pregunta a la impresora qué formularios declara
//! y, si alguno es del ancho del rollo, se pide ese formulario tal cual (mismo
//! ancho y mismo alto), que es papel que el driver conoce y no va a sustituir.
//! Si la impresora no declara ninguno, se manda el ancho del rollo y de alto lo
//! que mida el ticket, y decide el driver.
//!
//! Es la misma lógica que tenía la versión de Electron (`resolvePageSize`), con
//! los mismos márgenes, para que una impresora que ya funcionaba siga igual.

use serde::Serialize;

/// 1 px CSS = 264,5833 micras (96 ppp), la conversión de Chromium.
pub const MICRONS_PER_PIXEL: f64 = 264.5833;

/// Los drivers miden el rollo un poco justo (72, 76, 78 mm...) y no siempre
/// cuadran al milímetro, así que se acepta el formulario que más se le parezca.
pub const MICRONS_TOLERANCE: f64 = 2000.0;

/// Chromium no admite páginas por debajo de 353 micras.
pub const MIN_PAGE_MICRONS: f64 = 353.0;

/// Tope del alto de página: 1,5 m, de sobra para un rollo y por debajo del
/// límite de Chromium (200 pulgadas). Un rollo continuo declarado como "10 m"
/// no sirve como formulario.
pub const MAX_PAGE_MICRONS: f64 = 1_500_000.0;

/// Un formulario de papel declarado por el driver.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PaperForm {
    pub name: String,
    pub width_microns: f64,
    pub height_microns: f64,
    pub is_default: bool,
}

/// El tamaño de página con el que se imprime.
#[derive(Clone, Debug, PartialEq)]
pub struct PageSpec {
    pub width_microns: f64,
    pub height_microns: f64,
    /// El formulario del driver que se pide, si la impresora declara uno del
    /// ancho del rollo.
    pub form: Option<PaperForm>,
}

impl PageSpec {
    pub fn width_inches(&self) -> f64 {
        self.width_microns / 25_400.0
    }

    pub fn height_inches(&self) -> f64 {
        self.height_microns / 25_400.0
    }
}

/// Ancho del rollo en micras a partir del `pageSize` del TPV ('80mm', '58mm').
pub fn roll_microns(page_size: &str) -> Option<f64> {
    let number: String = page_size
        .trim()
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.' || *c == ',')
        .collect();
    let width: f64 = number.replace(',', ".").parse().ok()?;
    if !width.is_finite() || width <= 0.0 {
        return None;
    }
    Some((width * 1000.0).ceil())
}

/// Ancho en píxeles CSS con el que se maqueta el ticket. Son los valores que
/// usaba electron-pos-printer para la ventana de impresión, para que un ticket
/// salga con los mismos saltos de línea que antes.
pub fn css_width_px(roll_microns: f64) -> f64 {
    match roll_microns.round() as i64 {
        44_000 => 166.0,
        57_000 => 215.0,
        58_000 => 219.0,
        76_000 => 287.0,
        78_000 => 295.0,
        80_000 => 302.0,
        other => (other as f64 / MICRONS_PER_PIXEL).round(),
    }
}

pub fn px_to_microns(px: f64) -> f64 {
    px * MICRONS_PER_PIXEL
}

fn usable(form: &PaperForm) -> bool {
    form.width_microns.is_finite()
        && form.height_microns.is_finite()
        && form.width_microns >= MIN_PAGE_MICRONS
        && form.height_microns >= MIN_PAGE_MICRONS
        && form.height_microns <= MAX_PAGE_MICRONS
}

/// El formulario del ancho del rollo. Primero el que el driver tiene por
/// defecto, por si el ancho aparece en más de un formulario, y luego el primero
/// que coincida en el orden en que los declara.
pub fn pick_form(forms: &[PaperForm], roll_microns: f64) -> Option<PaperForm> {
    let mut candidates: Vec<&PaperForm> = forms
        .iter()
        .filter(|f| f.width_microns.is_finite())
        .collect();
    // sort_by es estable: entre los que no son por defecto se respeta el orden.
    candidates.sort_by_key(|f| !f.is_default);
    let found = candidates
        .into_iter()
        .find(|f| (f.width_microns - roll_microns).abs() <= MICRONS_TOLERANCE)?;
    usable(found).then(|| found.clone())
}

/// Decide la página: el formulario del rollo si la impresora lo declara, o el
/// ancho del rollo por el alto del ticket.
pub fn resolve_page(roll_microns: f64, content_height_px: f64, forms: &[PaperForm]) -> PageSpec {
    if let Some(form) = pick_form(forms, roll_microns) {
        return PageSpec {
            width_microns: form.width_microns,
            height_microns: form.height_microns,
            form: Some(form),
        };
    }

    let height = px_to_microns(content_height_px.max(1.0))
        .clamp(MIN_PAGE_MICRONS, MAX_PAGE_MICRONS)
        .ceil();
    PageSpec {
        width_microns: roll_microns,
        height_microns: height,
        form: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form(name: &str, w: f64, h: f64, is_default: bool) -> PaperForm {
        PaperForm {
            name: name.into(),
            width_microns: w,
            height_microns: h,
            is_default,
        }
    }

    #[test]
    fn parses_roll_width() {
        assert_eq!(roll_microns("80mm"), Some(80_000.0));
        assert_eq!(roll_microns("58mm"), Some(58_000.0));
        assert_eq!(roll_microns(" 57.5mm"), Some(57_500.0));
        assert_eq!(roll_microns("abc"), None);
        assert_eq!(roll_microns(""), None);
    }

    #[test]
    fn css_width_matches_electron_pos_printer() {
        assert_eq!(css_width_px(80_000.0), 302.0);
        assert_eq!(css_width_px(58_000.0), 219.0);
        assert_eq!(css_width_px(72_000.0), 272.0);
    }

    #[test]
    fn picks_roll_form_within_tolerance() {
        let forms = vec![
            form("A4", 210_000.0, 297_000.0, false),
            form("Roll Paper 80 x 297 mm", 79_500.0, 297_000.0, false),
        ];
        let page = resolve_page(80_000.0, 500.0, &forms);
        assert_eq!(page.form.as_ref().unwrap().name, "Roll Paper 80 x 297 mm");
        assert_eq!(page.width_microns, 79_500.0);
        assert_eq!(page.height_microns, 297_000.0);
    }

    #[test]
    fn prefers_default_form() {
        let forms = vec![
            form("80 x 200", 80_000.0, 200_000.0, false),
            form("80 x 3276", 80_000.0, 1_000_000.0, true),
        ];
        assert_eq!(pick_form(&forms, 80_000.0).unwrap().name, "80 x 3276");
    }

    #[test]
    fn rejects_unusable_form_and_falls_back_to_content() {
        // Un rollo continuo de 10 m no sirve como página.
        let forms = vec![form("Rollo continuo", 80_000.0, 10_000_000.0, true)];
        let page = resolve_page(80_000.0, 1000.0, &forms);
        assert!(page.form.is_none());
        assert_eq!(page.width_microns, 80_000.0);
        assert_eq!(page.height_microns, (1000.0 * MICRONS_PER_PIXEL).ceil());
    }

    #[test]
    fn falls_back_when_no_form_matches() {
        let forms = vec![form("A4", 210_000.0, 297_000.0, true)];
        let page = resolve_page(58_000.0, 10.0, &forms);
        assert!(page.form.is_none());
        assert_eq!(page.width_microns, 58_000.0);
        assert!(page.height_microns >= MIN_PAGE_MICRONS);
    }
}
