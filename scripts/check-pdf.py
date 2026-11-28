"""Comprueba el PDF que ha recibido la impresora: una sola página y del ancho
del rollo que pidió el TPV.

    python check-pdf.py fichero.pdf ancho_mm [texto_esperado]
"""
import sys

from pypdf import PdfReader

MM_PER_PT = 25.4 / 72


def preview(path):
    """Pinta la página en el log como texto, para ver cómo ha salido sin
    descargar el PDF."""
    try:
        import pypdfium2 as pdfium
    except ImportError:
        return
    page = pdfium.PdfDocument(path)[0]
    w, h = page.get_size()
    cols = 70
    scale = cols / w
    img = page.render(scale=scale * 2).to_pil().convert("L")
    img = img.resize((cols, max(1, int(h * scale * 0.5))))
    px = img.load()
    print("  +" + "-" * cols + "+")
    for y in range(img.height):
        row = "".join("#" if px[x, y] < 100 else "+" if px[x, y] < 200 else " " for x in range(cols))
        print("  |" + row + "|")
    print("  +" + "-" * cols + "+")


def main():
    path, width = sys.argv[1], float(sys.argv[2])
    expected = sys.argv[3] if len(sys.argv) > 3 else None
    tolerance = 2.0
    reader = PdfReader(path)
    pages = len(reader.pages)
    box = reader.pages[0].mediabox
    w = float(box.width) * MM_PER_PT
    h = float(box.height) * MM_PER_PT
    text = (reader.pages[0].extract_text() or "").strip().replace("\n", " | ")
    print(f"{path}: {pages} página(s), {w:.1f} x {h:.1f} mm")
    print(f"  texto: {text[:300]}")
    errors = []
    if pages != 1:
        errors.append(f"se esperaba 1 página y hay {pages}")
    if abs(w - width) > tolerance:
        errors.append(f"se esperaba un ancho de {width} mm y es de {w:.1f} mm")
    if expected and expected.lower() not in text.lower():
        errors.append(f"no aparece el texto {expected!r}")
    preview(path)
    if errors:
        print("  ERROR: " + "; ".join(errors))
        sys.exit(1)
    print("  OK")


if __name__ == "__main__":
    main()
