#!/usr/bin/env bash
# Regenerate the synthetic PDF fixtures with Ghostscript (brew install ghostscript).
# Everything here is invented: the institutions, the people, the numbers. SPECIMEN only.
#
#   statement-open.pdf          Aranya bank statement, April 2024, no password
#   statement-locked.pdf        same, user password ASHA3101 (RC4-128)
#   statement-locked-other.pdf  same, user password not-in-profile-77
#   statement-may.pdf           Aranya bank statement, May 2024 (balances chain from April)
#   statement-bad-total.pdf     like April, but the closing balance does not add up
#   form16-specimen.pdf         India Form 16 Part B style certificate, FY 2024-25
#   us-1099-int-specimen.pdf    US Form 1099-INT style statement, tax year 2024
#   note-unknown.pdf            a page that is no known document type
#   ais-specimen.pdf            India Annual Information Statement style page, FY 2024-25 (named, no dates)
#   tis-specimen.pdf            India Taxpayer Information Summary style page, AY 2025-26 (named, no dates)
#   statement-mixed.pdf         a typed header over a picture (a scanned part): text layer and picture
#                               on one page, for reading text in pictures
#   statement-logo.pdf          a statement whose bank name is only a logo (no name in its text),
#                               serial-number column, two-line header, summary box, June 2024
set -euo pipefail
cd "$(dirname "$0")"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

# Shared PostScript: `(text) x y t` shows text at x,y; `(text) xr y r` right-aligns at xr.
HEAD='%!PS
/F { findfont exch scalefont setfont } def
/t { moveto show } def
/r { moveto dup stringwidth pop neg 0 rmoveto show } def
'

statement() { # file month-name period-line opening rows... (rows as PS lines) closing
  local out="$1" period="$2" body="$3"
  cat > "$TMP/$out.ps" <<PS
$HEAD
16 /Helvetica-Bold F
(Aranya Co-operative Bank  -  SPECIMEN) 72 760 t
9 /Helvetica F
(Synthetic statement for testing. Not a real document.) 72 744 t
10 /Helvetica F
(Statement of Account) 72 720 t
(Account holder: Asha Rao) 72 704 t
(Account No: XXXXXXXX4321) 340 704 t
(Account type: Savings) 72 690 t
(IFSC: ARNY0000123) 340 690 t
($period) 72 676 t
(Currency: INR) 340 676 t
10 /Helvetica-Bold F
(Date) 72 646 t (Description) 140 646 t (Debit) 400 646 r (Credit) 470 646 r (Balance) 540 646 r
10 /Helvetica F
$body
showpage
PS
}

statement statement-open "Statement period: 01-Apr-2024 to 30-Apr-2024" '
(Opening Balance) 72 628 t (12,345.00) 540 628 r
(01-04-2024) 72 612 t (UPI/Sundar Stores) 140 612 t (1,250.00) 400 612 r (11,095.00) 540 612 r
(05-04-2024) 72 596 t (Salary - Example Employer Pvt Ltd) 140 596 t (85,000.00) 470 596 r (96,095.00) 540 596 r
(12-04-2024) 72 580 t (Rent April) 140 580 t (25,000.00) 400 580 r (71,095.00) 540 580 r
(30-04-2024) 72 564 t (Interest credit) 140 564 t (123.45) 470 564 r (71,218.45) 540 564 r
(Closing Balance) 72 540 t (71,218.45) 540 540 r
(Total Debits: 26,250.00    Total Credits: 85,123.45) 72 520 t'

statement statement-may "Statement period: 01-May-2024 to 31-May-2024" '
(Opening Balance) 72 628 t (71,218.45) 540 628 r
(06-05-2024) 72 612 t (Salary - Example Employer Pvt Ltd) 140 612 t (85,000.00) 470 612 r (1,56,218.45) 540 612 r
(10-05-2024) 72 596 t (Rent May) 140 596 t (25,000.00) 400 596 r (1,31,218.45) 540 596 r
(Closing Balance) 72 572 t (1,31,218.45) 540 572 r'

statement statement-bad-total "Statement period: 01-Jun-2024 to 30-Jun-2024" '
(Opening Balance) 72 628 t (1,31,218.45) 540 628 r
(05-06-2024) 72 612 t (Salary - Example Employer Pvt Ltd) 140 612 t (85,000.00) 470 612 r (2,16,218.45) 540 612 r
(Closing Balance) 72 588 t (2,20,000.00) 540 588 r'

cat > "$TMP/form16-specimen.ps" <<PS
$HEAD
14 /Helvetica-Bold F
(FORM NO. 16 - SPECIMEN) 72 760 t
9 /Helvetica F
(Synthetic certificate for testing. Not a real document.) 72 746 t
10 /Helvetica F
(PART B) 72 724 t
(Certificate under section 203 of the Income-tax Act, 1961 for tax deducted at source on salary) 72 710 t
(Name and address of the Employer: Example Employer Pvt Ltd, Pune) 72 690 t
(Name of the Employee: Asha Rao) 72 676 t
(TAN of the Deductor: PNEX00000A) 72 662 t
(Assessment Year: 2025-26) 72 648 t
(Period with the Employer: From 01-04-2024 To 31-03-2025) 72 634 t
(Gross Salary) 72 610 t (10,20,000.00) 540 610 r
(Total tax deducted) 72 594 t (85,500.00) 540 594 r
showpage
PS

cat > "$TMP/us-1099-int-specimen.ps" <<PS
$HEAD
14 /Helvetica-Bold F
(Form 1099-INT  Interest Income  2024  -  SPECIMEN) 72 760 t
9 /Helvetica F
(Synthetic statement for testing. Not a real document.) 72 746 t
10 /Helvetica F
(PAYER'S name: Kosh Savings Bank, N.A.) 72 720 t
(RECIPIENT'S name: Asha Rao) 72 706 t
(Account number: ****7788) 72 692 t
(For calendar year 2024) 72 678 t
(1 Interest income) 72 650 t (\$1,234.56) 540 650 r
(4 Federal income tax withheld) 72 634 t (\$0.00) 540 634 r
showpage
PS

cat > "$TMP/note-unknown.ps" <<PS
$HEAD
12 /Helvetica F
(Things to bring on Saturday) 72 760 t
(Umbrella, the blue folder, two pens.) 72 740 t
showpage
PS

cat > "$TMP/ais-specimen.ps" <<PS
$HEAD
14 /Helvetica-Bold F
(Annual Information Statement \(AIS\) - SPECIMEN) 72 760 t
9 /Helvetica F
(Synthetic statement for testing. Not a real document.) 72 746 t
10 /Helvetica F
(Financial Year: 2024-25) 72 724 t (Assessment Year: 2025-26) 340 724 t
(PAN: ABCDE1234F) 72 708 t (Name: Asha Rao) 340 708 t
10 /Helvetica-Bold F
(Part B1 - Information relating to tax deducted or collected at source) 72 680 t
10 /Helvetica F
(Salary - Example Employer Pvt Ltd) 72 662 t (10,20,000.00) 420 662 r (85,500.00) 540 662 r
(Interest from deposit - Aranya Co-operative Bank) 72 646 t (12,400.00) 420 646 r (1,240.00) 540 646 r
10 /Helvetica-Bold F
(Part B2 - SFT information) 72 618 t
10 /Helvetica F
(Interest from savings bank - Aranya Co-operative Bank) 72 600 t (2,370.35) 420 600 r
showpage
PS

cat > "$TMP/tis-specimen.ps" <<PS
$HEAD
14 /Helvetica-Bold F
(Taxpayer Information Summary \(TIS\) - SPECIMEN) 72 760 t
9 /Helvetica F
(Synthetic summary for testing. Not a real document.) 72 746 t
10 /Helvetica F
(PAN: ABCDE1234F) 72 724 t (Assessment Year: 2025-26) 340 724 t
10 /Helvetica-Bold F
(Information Category) 72 696 t (Processed Value) 420 696 r (Derived Value) 540 696 r
10 /Helvetica F
(Salary) 72 678 t (10,20,000.00) 420 678 r (10,20,000.00) 540 678 r
(Interest from savings bank) 72 662 t (2,370.35) 420 662 r (2,370.35) 540 662 r
(Interest from deposit) 72 646 t (12,400.00) 420 646 r (12,400.00) 540 646 r
showpage
PS

gs_pdf() { gs -q -dNOPAUSE -dBATCH -dSAFER -sDEVICE=pdfwrite -dCompatibilityLevel=1.4 "$@"; }
# The bank's name is a picture here, as on many real statements: only a coloured box is drawn.
cat > "$TMP/statement-logo.ps" <<'PS'
%!PS
/F { findfont exch scalefont setfont } def
/t { moveto show } def
/r { moveto dup stringwidth pop neg 0 rmoveto show } def
0.15 0.35 0.65 setrgbcolor 72 742 90 34 rectfill 0 setgray
9 /Helvetica F
(Synthetic document for testing. Not a real document. SPECIMEN) 200 764 t
10 /Helvetica F
(Customer: Meera Iyer) 72 716 t
(Branch: Riverside) 340 716 t
(A/c No :) 72 700 t (00012345678901) 150 700 t
(Period : 01/06/2024 - 30/06/2024) 340 700 t
10 /Helvetica-Bold F
(Opening Bal) 72 672 t (Total Withdrawal) 200 672 t (Total Deposit) 330 672 t (Closing Bal) 460 672 t
10 /Helvetica F
(50,000.00) 72 658 t (7,345.50) 200 658 t (20,154.50) 330 658 t (62,809.00) 460 658 t
9 /Helvetica-Bold F
(Sl) 60 630 t (Txn) 85 630 t (Value) 140 630 t (Particulars) 200 630 t (Chq) 330 630 t (Withdrawal) 420 630 r (Deposit) 480 630 r (Balance) 550 630 r
(No) 60 619 t (Date) 85 619 t (Date) 140 619 t (No) 330 619 t (Amt \(Rs.\)) 420 619 r (Amt \(Rs.\)) 480 619 r (\(Rs.\)) 550 619 r
9 /Helvetica F
(1) 60 600 t (03/06/2024) 85 600 t (03/06/2024) 140 600 t (NEFT-ACME LTD) 200 600 t (20,000.00) 480 600 r (70,000.00) 550 600 r
(2) 60 586 t (10/06/2024) 85 586 t (10/06/2024) 140 586 t (ATM WDL) 200 586 t (5,000.00) 420 586 r (65,000.00) 550 586 r
(3) 60 572 t (15/06/2024) 85 572 t (15/06/2024) 140 572 t (BILL PAY) 200 572 t (000123) 330 572 t (2,345.50) 420 572 r (62,654.50) 550 572 r
(4) 60 558 t (30/06/2024) 85 558 t (30/06/2024) 140 558 t (INT CR) 200 558 t (154.50) 480 558 r (62,809.00) 550 558 r
(This is a computer generated document.) 72 520 t
showpage
PS

# A typed header over a picture, as when a bank stamps a header on a scan. The picture is a grey
# 8x8 raster scaled over most of the page; it holds no readable text (the test checks the areas).
cat > "$TMP/statement-mixed.ps" <<'PS'
%!PS
/F { findfont exch scalefont setfont } def
9 /Helvetica F
(Synthetic document for testing. Not a real document. SPECIMEN) 72 764 moveto show
10 /Helvetica F
(Aranya Co-operative Bank  Statement of account) 72 740 moveto show
gsave 72 200 translate 468 500 scale
8 8 8 [8 0 0 -8 0 8]
{<F0E0F0E0F0E0F0E0E0F0E0F0E0F0E0F0F0E0F0E0F0E0F0E0E0F0E0F0E0F0E0F0F0E0F0E0F0E0F0E0E0F0E0F0E0F0E0F0F0E0F0E0F0E0F0E0E0F0E0F0E0F0E0F0>}
image grestore
showpage
PS

for f in statement-open statement-may statement-bad-total form16-specimen us-1099-int-specimen note-unknown statement-logo statement-mixed ais-specimen tis-specimen; do
  gs_pdf -sOutputFile="$f.pdf" "$TMP/$f.ps"
done
gs_pdf -sOwnerPassword=specimen-owner -sUserPassword=ASHA3101 \
  -dEncryptionR=3 -dKeyLength=128 -sOutputFile=statement-locked.pdf "$TMP/statement-open.ps"
gs_pdf -sOwnerPassword=specimen-owner -sUserPassword=not-in-profile-77 \
  -dEncryptionR=3 -dKeyLength=128 -sOutputFile=statement-locked-other.pdf "$TMP/statement-open.ps"
ls -l *.pdf
