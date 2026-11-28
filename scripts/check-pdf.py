"""Comprueba el PDF que ha recibido la impresora en la autoprueba.

    python check-pdf.py fichero.pdf [--width MM] [--height MM]

Siempre: una sola página y con algo impreso (se pinta en el log para ver cómo
ha salido sin descargar el PDF). Con --width/--height, además, que el papel
sea de ese tamaño (±2 mm).
"""
import argparse
import sys

import pypdfium2 as pdfium

MM_PER_PT = 25.4 / 72
COLS = 64


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("pdf")
    parser.add_argument("--width", type=float)
    parser.add_argument("--height", type=float)
    args = parser.parse_args()

    doc = pdfium.PdfDocument(args.pdf)
    pages = len(doc)
    page = doc[0]
    w_pt, h_pt = page.get_size()
    w, h = w_pt * MM_PER_PT, h_pt * MM_PER_PT
    print(f"{args.pdf}: {pages} pagina(s), {w:.1f} x {h:.1f} mm")

    # Render en gris y recorte a lo que tiene tinta, para verlo en el log.
    scale = 150 / 72
    img = page.render(scale=scale, grayscale=True).to_pil().convert("L")
    bbox = img.point(lambda p: 255 if p < 200 else 0).getbbox()
    errors = []
    if pages != 1:
        errors.append(f"se esperaba 1 pagina y hay {pages}")
    if args.width is not None and abs(w - args.width) > 2:
        errors.append(f"se esperaba un ancho de {args.width} mm y es de {w:.1f} mm")
    if args.height is not None and abs(h - args.height) > 2:
        errors.append(f"se esperaba un alto de {args.height} mm y es de {h:.1f} mm")
    if bbox is None:
        errors.append("la pagina esta en blanco")
    else:
        left, top, right, bottom = bbox
        print(
            f"  tinta: {left / scale * MM_PER_PT:.0f}-{right / scale * MM_PER_PT:.0f} mm "
            f"de ancho, {top / scale * MM_PER_PT:.0f}-{bottom / scale * MM_PER_PT:.0f} mm de alto"
        )
        crop = img.crop(bbox)
        rows = max(1, int(crop.height * COLS / crop.width * 0.5))
        small = crop.resize((COLS, rows))
        px = small.load()
        print("  +" + "-" * COLS + "+")
        for y in range(rows):
            line = "".join(
                "#" if px[x, y] < 110 else "+" if px[x, y] < 210 else " " for x in range(COLS)
            )
            print("  |" + line + "|")
        print("  +" + "-" * COLS + "+")

    if errors:
        print("  ERROR: " + "; ".join(errors))
        sys.exit(1)
    print("  OK")


if __name__ == "__main__":
    main()
