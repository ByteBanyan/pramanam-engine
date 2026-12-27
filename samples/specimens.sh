#!/usr/bin/env bash
# Draw one-page synthetic PDFs with Ghostscript (brew install ghostscript) from a plain list:
#   samples/specimens.sh samples/us    reads samples/us/specimens.txt, writes samples/us/<id>.pdf
# In the list, "=== id" starts a page (id: the document type); " | " starts the next column.
# Everything in the lists is invented: people, companies, numbers. SPECIMEN only.
set -euo pipefail
cd "$1"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
awk -v tmp="$TMP" '
  /^=== / { if (f) { print "showpage" > f; close(f) }
            f = tmp "/" $2 ".ps"; y = 760
            print "%!PS\n/Helvetica findfont 9 scalefont setfont" > f
            print "72 780 moveto (SPECIMEN - synthetic, not a real document) show" > f; next }
  f && NF { n = split($0, c, / \| /)
            x = 40; w = n > 4 ? 105 : 150
            for (i = 1; i <= n; i++) {
              long = length(c[i]) * 6 + 12
              gsub(/[()\\]/, "\\\\&", c[i])
              printf "%d %d moveto (%s) show\n", x, y, c[i] > f
              x += long > w ? long : w }
            y -= 16 }
  END { print "showpage" > f }' specimens.txt
for ps in "$TMP"/*.ps; do
  gs -q -dNOPAUSE -dBATCH -sDEVICE=pdfwrite -dCompatibilityLevel=1.7 \
    -sOutputFile="$(basename "$ps" .ps).pdf" "$ps"
done
