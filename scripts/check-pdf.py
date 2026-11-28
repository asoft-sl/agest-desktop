"""Comprueba el PDF que ha recibido la impresora: una sola página y del ancho
del rollo que pidió el TPV.

    python check-pdf.py fichero.pdf ancho_mm [texto_esperado]
"""
import sys

from pypdf import PdfReader

MM_PER_PT = 25.4 / 72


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
    if errors:
        print("  ERROR: " + "; ".join(errors))
        sys.exit(1)
    print("  OK")


if __name__ == "__main__":
    main()
