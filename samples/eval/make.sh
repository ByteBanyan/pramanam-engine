#!/usr/bin/env bash
# Evaluation statements for the scorecard (engine/examples/scorecard.rs). Invented banks, people
# and numbers; SPECIMEN only. Each PDF has a truth file (<name>.truth.json) written by hand,
# before any reader ran on it. Layouts deliberately differ from what the rules were built on.
#
#   eval-drcr.pdf      one amount column + DR/CR column, "Cr" balances, B/F and C/F rows,
#                      bank name drawn as a logo (not in the text layer), April 2025, India
#   eval-us.pdf        US credit union: summary box, separate deposits and withdrawals
#                      sections, dates without a year, no running balance, March 2025
#   eval-twopage.pdf   Canadian statement over two pages, month-name dates, January 2025
#   eval-scan.pdf      eval-drcr rasterised: no text layer at all (needs OCR)
# Needs Ghostscript (brew install ghostscript) and macOS sips.
set -euo pipefail
cd "$(dirname "$0")"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
HEAD='%!PS
/F { findfont exch scalefont setfont } def
/t { moveto show } def
/r { moveto dup stringwidth pop neg 0 rmoveto show } def
'
gs_pdf() { gs -q -dNOPAUSE -dBATCH -sDEVICE=pdfwrite -dCompatibilityLevel=1.7 "$@"; }

cat > "$TMP/eval-drcr.ps" <<PS
$HEAD
% Logo: the bank name as outlines only, so it is visible but not in the text layer.
0.1 0.45 0.25 setrgbcolor 72 730 150 40 rectfill
1 setgray 22 /Helvetica-Bold F 82 742 moveto (NEEM BANK) true charpath fill 0 setgray
8 /Helvetica F (Synthetic statement for testing. Not a real document. SPECIMEN) 330 770 t
9 /Helvetica F
(BRANCH : GANDHI ROAD) 330 752 t
(IFSC : NEEM0004411) 330 740 t
(CUSTOMER : R K SUNDARAM) 72 710 t
(ACCOUNT NUMBER) 72 696 t
(SB 012345678912) 72 684 t
(STATEMENT FOR THE PERIOD 01/04/2025 TO 30/04/2025) 260 696 t
9 /Helvetica-Bold F
(DATE) 72 652 t (PARTICULARS) 135 652 t (CHQ.NO) 300 652 t (AMOUNT) 420 652 r (DR/CR) 432 652 t (BALANCE) 540 652 r
9 /Helvetica F
(01-APR-25) 72 636 t (B/F) 135 636 t (10,000.00 Cr) 540 636 r
(02-APR-25) 72 622 t (NEFT SALARY ACME TOOLS) 135 622 t (50,000.00) 420 622 r (CR) 440 622 t (60,000.00 Cr) 540 622 r
(05-APR-25) 72 608 t (ATM WDL GANDHI RD) 135 608 t (5,000.00) 420 608 r (DR) 440 608 t (55,000.00 Cr) 540 608 r
(11-APR-25) 72 594 t (UPI/GROCER/STORE) 135 594 t (1,234.50) 420 594 r (DR) 440 594 t (53,765.50 Cr) 540 594 r
(18-APR-25) 72 580 t (ACH ELECTRICITY) 135 580 t (004512) 300 580 t (2,100.00) 420 580 r (DR) 440 580 t (51,665.50 Cr) 540 580 r
(30-APR-25) 72 566 t (INT CREDIT) 135 566 t (145.25) 420 566 r (CR) 440 566 t (51,810.75 Cr) 540 566 r
(30-APR-25) 72 552 t (C/F) 135 552 t (51,810.75 Cr) 540 552 r
showpage
PS

cat > "$TMP/eval-us.ps" <<PS
$HEAD
14 /Helvetica-Bold F (Kestrel Federal Credit Union) 72 750 t
8 /Helvetica F (Synthetic statement for testing. Not a real document. SPECIMEN) 72 738 t
10 /Helvetica F
(Jordan Ellis) 72 716 t
(Statement period: March 1, 2025 through March 31, 2025) 300 716 t
(Account number: ****5521) 300 702 t
11 /Helvetica-Bold F (Account summary) 72 676 t
10 /Helvetica F
(Beginning balance on March 1) 72 660 t (\$2,450.10) 300 660 r
(Deposits and other additions) 72 646 t (3,200.00) 300 646 r
(Withdrawals and other subtractions) 72 632 t (-1,175.35) 300 632 r
(Ending balance on March 31) 72 618 t (\$4,474.75) 300 618 r
11 /Helvetica-Bold F (Deposits and other additions) 72 590 t
10 /Helvetica-Bold F (Date) 72 574 t (Description) 120 574 t (Amount) 400 574 r
10 /Helvetica F
(03/03) 72 560 t (Payroll ACME TOOLS INC) 120 560 t (1,600.00) 400 560 r
(03/17) 72 546 t (Payroll ACME TOOLS INC) 120 546 t (1,600.00) 400 546 r
(Total deposits and other additions) 120 530 t (\$3,200.00) 400 530 r
11 /Helvetica-Bold F (Withdrawals and other subtractions) 72 502 t
10 /Helvetica-Bold F (Date) 72 486 t (Description) 120 486 t (Amount) 400 486 r
10 /Helvetica F
(03/05) 72 472 t (Rent share - Zelle to M PARK) 120 472 t (900.00) 400 472 r
(03/12) 72 458 t (Card purchase GREENLEAF GROCERY) 120 458 t (175.35) 400 458 r
(03/28) 72 444 t (City utilities autopay) 120 444 t (100.00) 400 444 r
(Total withdrawals and other subtractions) 120 428 t (-\$1,175.35) 400 428 r
showpage
PS

cat > "$TMP/eval-twopage.ps" <<PS
$HEAD
/hdr {
  14 /Helvetica-Bold F (Birchwood Savings) 72 750 t
  8 /Helvetica F (Synthetic statement for testing. Not a real document. SPECIMEN) 72 738 t
  10 /Helvetica F
  (Account: 00412-7788 1029) 72 716 t
  (January 1, 2025 to January 31, 2025) 330 716 t
  10 /Helvetica-Bold F
  (Date) 72 690 t (Transaction) 140 690 t (Withdrawals \(\$\)) 400 690 r (Deposits \(\$\)) 470 690 r (Balance \(\$\)) 540 690 r
  10 /Helvetica F
} def
hdr
(Jan 01, 2025) 72 672 t (Opening Balance) 140 672 t (3,000.00) 540 672 r
(Jan 02, 2025) 72 656 t (Payroll deposit) 140 656 t (2,500.00) 470 656 r (5,500.00) 540 656 r
(Jan 04, 2025) 72 640 t (Mortgage payment) 140 640 t (1,800.00) 400 640 r (3,700.00) 540 640 r
(Jan 09, 2025) 72 624 t (Groceries - PRAIRIE MARKET) 140 624 t (210.40) 400 624 r (3,489.60) 540 624 r
(Jan 15, 2025) 72 608 t (Phone bill) 140 608 t (65.00) 400 608 r (3,424.60) 540 608 r
(Continued on next page) 72 100 t
showpage
hdr
(Balance forward) 140 672 t (3,424.60) 540 672 r
(Jan 16, 2025) 72 656 t (Payroll deposit) 140 656 t (2,500.00) 470 656 r (5,924.60) 540 656 r
(Jan 20, 2025) 72 640 t (Home insurance) 140 640 t (140.00) 400 640 r (5,784.60) 540 640 r
(Jan 27, 2025) 72 624 t (Transfer to TFSA) 140 624 t (1,000.00) 400 624 r (4,784.60) 540 624 r
(Jan 31, 2025) 72 608 t (Interest) 140 608 t (3.15) 470 608 r (4,787.75) 540 608 r
(Jan 31, 2025) 72 592 t (Closing Balance) 140 592 t (4,787.75) 540 592 r
showpage
PS

for f in eval-drcr eval-us eval-twopage; do gs_pdf -sOutputFile="$f.pdf" "$TMP/$f.ps"; done
# The scan: rasterise, then wrap the image in a PDF (no text layer).
gs -q -dNOPAUSE -dBATCH -sDEVICE=png16m -r150 -sOutputFile="$TMP/scan.png" "$TMP/eval-drcr.ps"
sips -s format pdf "$TMP/scan.png" --out eval-scan.pdf >/dev/null
echo "made eval PDFs"
