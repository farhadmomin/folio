# Folio

A small, fast PDF viewer and editor for Windows, written in Rust.

**[Download Folio](https://github.com/farhadmomin/folio-releases/releases/latest/download/folio-setup.exe)** for Windows, or build it yourself as described below.

**The name.** A folio is a leaf of a book, and the word for a page number. It is short and easy to say.
Alternatives: **Leaflet**, **Quire** (a gathered set of pages), **Vellum**. None has been checked for trademarks.

## Build and run

```powershell
./build.ps1
```

The program is `target\release\folio.exe`. It needs no installer or extra files. Open a PDF with Ctrl+O,
by dropping it on the window, or by passing its path as an argument. `./build.ps1 test` runs the tests.
`./build.ps1 test --ignored` runs the slower ones that need Microsoft Print to PDF and Microsoft Word.

The build needs Rust's `x86_64-pc-windows-gnu` toolchain, plus `dlltool` and `windres` from Strawberry Perl.
`.cargo/config.toml` sets where those two are.

**The icon.** One strip of paper, folded into an F, with a highlighter stroke as the middle arm.
`assets/make_icon.py` draws it (needs Python with Pillow).

## Feature survey

Compared with Acrobat, Foxit, PDF-XChange, SumatraPDF and Okular in December 2026, from web search summaries of
product pages and reviews. Rows about links, bookmarks, passwords for opening files, and annotations come from
general knowledge.

| Need | Feature | Folio 0.4 |
|---|---|---|
| Essential | Continuous scroll, zoom, fit width, go to page | Yes |
| Essential | Page thumbnails | Yes |
| Essential | Find in document | Yes |
| Essential | Select and copy text | Yes |
| Essential | Save, save as, undo, redo, unsaved-changes prompt | Yes |
| Essential | Highlight, underline, strikethrough, pen, box, typed text, sticky notes | Yes, as standard PDF annotations |
| Essential | Rotate, delete, reorder, insert and extract pages | Yes |
| Essential | Print: page subsets, paper size, orientation, scaling, several pages per sheet, preview | Yes |
| Expected | Turn pages while reading, without changing the file | Yes |
| Advanced | Booklet and poster printing (Acrobat) | Yes |
| Expected | OCR for scanned pages | Yes |
| Expected | Convert to Word, text, PNG, JPEG, or a PDF of chosen pages | Yes |
| Expected | Make a PDF from pictures or a Word file | Yes |
| Expected | Night mode | Yes |
| Expected | Cover an area in white | Yes, but only visually: the content stays in the file |
| Expected | Clickable links, contents panel from bookmarks | Yes |
| Advanced | Add, rename or move bookmarks | Yes |
| Expected | Fill in forms, add a signature image | Yes |
| Expected | Open files that need a password | Yes |
| Expected | Move or delete an existing annotation | Yes |
| Expected | Change the text already in a PDF | Yes, one line at a time |
| Expected | True redaction (Acrobat Pro, Foxit) | Yes |
| Expected | Several files at once | Yes, in tabs or in windows of their own |
| Expected | Reopen a file where it was left (SumatraPDF, Okular) | Yes |
| Advanced | Password protection, watermark, headers, footers and page numbers (Foxit) | Yes |
| Advanced | Compare two versions (Acrobat Pro, Foxit) | Yes |
| Advanced | Stamps and measuring (PDF-XChange), Bates numbers, digital signatures | Yes. Signatures carry no time stamp from an authority |

## The window

Tools are on the left, the ones used most are below the page, and pages and page controls are on the right.

- **Tabs:** they appear above everything else once a second PDF is open. See *Tabs, windows, places and updates*.
- **Top:** the menu (three lines) with files, windows and updates, then a switch for the tools panel: **Tools**,
  **Edit**, **Comment**, **Organize**, **Sign** and **Convert**. Undo, redo, save, print and find are on the right.
- **Left:** the tools panel. **Tools** shows everything as tiles. Choose one to see its parts, and use the arrow to
  return. Click the part of the switch in use, or the cross, to close the panel.
- **Below the page:** the dock, with the tools used most. The choices of the tool in use, such as colors, are above it.
- **Right:** page thumbnails and contents on top. Below are the page number, previous and next, turn page, fit and
  zoom. Click the percentage for fixed sizes. The thumbnails follow the page you are reading.
- **Start page:** with no PDF open, the files read last are listed, if **Reopen where I left off** is on.
- In a narrow window, only one of the tools panel and the list on the right is open at a time, so the page keeps
  its room. Zooming, opening a panel and changing the size of the window keep your place in the document.
- F11 fills the whole screen, and F11 again leaves it.

**Organize > Delete page** takes the page out of the file for good, with its text, pictures and what was filled in
on it. **Extract pages** does the same for the pages that are left out of the new file.

**Turn page** (Ctrl+R) turns the page you are reading and leaves the file alone. Right-click it, or use the menu, for the
other direction and for all pages. The turn is forgotten when the PDF is closed, and a page turns back when you type
on it. **Organize > Rotate** changes the file.

## Links and contents

With the Select tool, point at a link to see where it goes, then click it. Links to a place in the PDF jump there;
web and mail addresses open in your usual program. Folio does not open links that start programs, open other files
or run scripts, and says so. Addresses that are only printed as text are not links.

If the PDF has bookmarks, the **Contents** button at the top right shows them. The current section is green, and the
arrows fold and unfold. The **Back** arrow in the dock, or Alt+Left, returns to where you were.

**Ctrl+B** adds a bookmark for the place you are reading. The buttons above the list, or a right-click, rename a bookmark,
move it up, down, in or out, point it at the current place, or delete it with everything below it.

## Comments, stamps and measuring

**Comment** has highlight, underline, strikethrough, pen, box, text, sticky notes, stamps and measuring. They are standard
PDF annotations, so other programs show them too.

- To change one, choose **Move or delete** (V) and click it. Drag it to move it, drag its corner to resize it where that
  makes sense, or press Delete. Notes and typed text can be written again. This works for most annotations made by other
  programs as well.
- **Stamp** has common words, or type your own, with or without the date.
- **Measure** gives distances and areas. Set the scale of the drawing first, such as 1:100, and the unit.

## Headers, page numbers and watermarks

**Numbering** puts text in six places at the top and bottom of the chosen pages: page numbers, as `2` or as
`Page 2 of 66`, the date, the file name, or
**Bates numbers** (a number of its own for every page, with a prefix, as used for legal files). **Watermark** puts words or a
picture across the pages. Both can be replaced or removed later, if Folio made them. They use Western European letters.

## Passwords

A PDF with a password asks for it. **Protect** puts one on a file when you save it, with AES-256. The password is needed
either to open the file, or only to change it, and then you choose whether others may print and copy.

- Limits set by the owner of a PDF are kept, until the owner's password is typed in.
- A password that is only needed for changes is a request to other programs, not a lock. Not every program keeps to it.
- Folio does not keep passwords. If one is lost, the file cannot be opened any more.

## Comparing two versions

Open the newer PDF, choose **Compare**, and pick the older one. Words that were added, removed or changed are marked on the
page and listed on the left, and so are pictures and drawings that look different. Click one to go there.

- Text that moved to another place counts as removed and added.
- Pictures are only compared on pages whose text stayed in place.
- Scans have no text, so only their looks are compared. Run OCR on both for words.

## Forms and signature

Fields you can fill in are tinted green. With the Select tool, click a text box to type, click a tick box or round
button to set it, and click a list to choose. Tab goes to the next text box or list, Shift+Tab to the one before,
Enter finishes a one-line box, and Esc leaves it unchanged.

**Sign** in the dock makes a signature: draw it, or use a photo or scan of it, and Folio removes the paper.
Then drag it into place, drag the green dot to resize it, and press **Place here** or Enter. Clicking an empty
signature field puts it there. The signature is remembered only until you close Folio.

- This is a picture of a signature. It does not prove who signed or that the file is unchanged. For that, sign with a
  certificate.
- Forms can be filled with Western European letters only.
- Calculations and checks written as scripts in a form do not run. Forms made only with Adobe's old XFA format
  cannot be filled in.
- Buttons and fields marked read-only are left alone.

**Sign with a certificate** (in the **Sign** panel) adds a digital signature. It shows who signed, and that nothing was
changed since. Use a certificate from Windows, or a `.pfx` or `.p12` file, or let Folio make one in your name.

- A certificate you make yourself shows that the file is unchanged, but not who you are: anybody can make one with any
  name. For contracts, get one from an authority, and check what the law where you live asks for.
- Sign last and then save. Any later change makes the signature invalid, except another signature.
- The panel also lists the signatures already in a PDF and checks them. Whether a certificate was withdrawn by its
  authority is not checked, because that would need the internet. A certificate that is no longer valid today is
  shown in orange: without a time stamp, nobody can prove it was valid on the day of signing.
- The time comes from the clock of your computer. PDFs with a password cannot be signed.

## Editing text

Choose **Edit** (E) and click a line. Type, then press Enter. The bar at the bottom sets size and color or
deletes the line, and dragging a line moves it. Words you do not touch keep their own font, size and color.

- One line at a time: a longer line is not wrapped onto the next.
- PDFs often hold only the letters they use. Folio looks for a missing letter on nearby pages, then uses a similar
  standard font and says so. Letters outside Western European that the PDF's font lacks are refused.
- Every change is read back first. If anything else on the page would move, the change is refused.
- Scans hold pictures of text, which cannot be changed this way.
- Typed text, stamps, headers and form values use the fonts every PDF program has, which hold Western letters only.
  Other letters are refused with a message, instead of being printed as question marks.
- A PDF whose list of pages is damaged is shown, but changes to it are refused: they could land on the wrong page.

## Redaction

**Redact** deletes content from the PDF, while **Cover** only hides it. Drag over what should go, or search for a
word and press **Mark found**. Click a mark to take it away. Then press **Remove**. Saving, printing and converting
wait until the marks are removed or cleared, and the first save asks for a new name so the original stays.

- Text, drawings and picture pixels under a mark are deleted. So are notes, links and form fields that touch it, and
  bookmark titles, document properties and screen reader text that repeat it.
- The page is read and drawn again as a check. If a page cannot be cleaned safely, it becomes a picture with the
  marked areas black. Its other text stays searchable. Folio says which pages.
- If the same text is still on a page, Folio names the page. It cannot recognize text inside pictures, and it does not
  look into attached files. It also says so if a covered picture is drawn somewhere else in the file, where it is
  still whole.
- The size of a black box still shows how long the text was.
- Undo works until the PDF is closed. The original file and other copies are not changed.

## Tabs, windows, places and updates

- PDFs open in tabs, including those you double-click in a folder. Drag a tab to move it, and middle-click or Ctrl+W
  closes it. A tab is read when you first look at it.
- To see two PDFs side by side, right-click a tab and choose **Move to a new window**, or use **Open in new window** in
  the menu. Turn off **Open PDFs in tabs** there if every PDF should get a window of its own.
- **Reopen where I left off** keeps the page, position and zoom of the last 300 PDFs in
  `%LOCALAPPDATA%\Folio\places.txt`, together with their file paths. It stays on this computer. Turning it off, or
  **Delete cache**, removes the list.
- **Check for updates** asks GitHub for the newest release, only when pressed. `assets/updates.txt` holds the address
  of the repository with the releases. A release needs `folio-setup.exe` and `version.txt`, which
  `./build.ps1 release` puts in `target\dist`. Raise the version in `Cargo.toml` and `setup/Cargo.toml` first.

## Print, OCR and convert

All three share the same page choices: all pages, the current page, or a range such as `1-5, 8, 11-`,
then odd only or even only.

**Print** shows a preview of each sheet and has these choices:

- **Paper size:** every paper the printer offers, with the common ones first.
- **Orientation:** auto, portrait or landscape. Auto turns the paper so the pages come out largest.
- **Scale:** fit, actual size, shrink only pages that are too large, or 10 to 400 percent.
- **Pages per sheet:** 1, 2, 4, 6, 9, 16, or your own rows and columns, with the page order and a border.
- **Booklet:** two pages per side in folding order. Fold the stack in the middle, and staple it.
- **Poster:** each page spread over several sheets, with an overlap and marks for cutting.
- Copies, reverse order and quality. **Properties** opens the printer's own settings, such as the tray.
- The printer, paper, sides and quality of the last print are offered again until Folio is closed.

Printers that turn the paper themselves have a choice for printing on both sides. "Both sides by hand" is for printers that print one side at a time: it prints the fronts, waits while you
turn the stack over, then prints the backs. Try it with 4 pages first to learn which way your stack goes. If printing
the backs fails or is cancelled, the same step is offered again.

**OCR** uses the recognition built into Windows, so nothing leaves the PC. It adds invisible text over the
scan, and follows pages that were scanned slightly crooked. Languages come from Windows settings, and text in any
of them is stored as it was read: Russian, Greek, Polish, Japanese and so on.

**Convert** to Word gives text you can go on writing in, set out like the PDF: paragraphs, columns, indents and
spacing, bold, italic and underlined text, sizes, colors, bulleted lists, links, tables with merged cells, and
pictures. Text that repeats at the top and bottom of the pages becomes real headers and footers, with page numbers
that count by themselves.

- It is a close copy, not an exact one. A line can break at another word, and a very full page can run over onto the
  next. If a font of the PDF is not installed, the most similar one is used, with letters made wider or narrower to fit.
- Tables without lines are guessed from three or more rows with aligned columns, so check them: some may be missed or
  wrongly made.
- Charts and drawings made of shapes become pictures, with their labels inside the picture. A few words printed on a
  photo stay in the picture as well. Lines between columns, the boxes of form fields, a word printed across the page
  such as DRAFT, and signs that the PDF gives no letter for are left out.
- Text written from right to left, such as Arabic and Hebrew, and text written top to bottom do not come out in the
  right order. Pages larger than 22 inches are not scaled down.
- For scans, run OCR first.

Opening a picture or a Word file turns it into a new PDF; Word files need Microsoft Word installed. Several pictures
chosen together become one PDF, a TIFF scan gives all of its pages, and each Word file gets a tab of its own.
Screenshots and drawings are stored exactly, and photos as JPEG. Opening a Word file can be cancelled; a Word file
with a password has to lose the password in Word first.

## Install

`folio-setup.exe` installs Folio for the current user, without administrator rights. Its window asks for:

- **The folder**, on any drive. It starts with `%LOCALAPPDATA%\Programs\Folio`, or with the folder Folio is in already.
  In a folder that holds other things, such as `D:\` or `D:\Programs`, Folio gets a folder of its own.
- **An icon on the desktop** and **an icon in the Start menu**, each with a tick box.

Folio is then listed under **Open with** for PDFs and in **Settings > Default apps**. The usual PDF program stays the
one that opens them, until you choose Folio there yourself. Run the setup again to move Folio to another folder or to
change the icons. Remove it in **Settings > Apps**: the program, its icons and its entries go, and other files in its
folder stay. The setup is not signed, so Windows may warn about an unknown publisher.

Without a window: `folio-setup.exe /silent`, with `/dir=FOLDER`, `/desktop` or `/nodesktop`, and `/menu` or `/nomenu`.
An update from inside Folio keeps the folder and the icons.

## Shortcuts

| Keys | Action |
|---|---|
| Ctrl+O, Ctrl+S, Ctrl+Shift+S | Open, save, save as |
| Ctrl+T, Ctrl+W | New tab, close tab |
| Ctrl+Tab, Ctrl+Shift+Tab | Next tab, previous tab |
| Ctrl+N, Ctrl+Shift+O | New window, open in new windows |
| Ctrl+P | Print |
| Ctrl+Z, Ctrl+Y | Undo, redo |
| Ctrl+F, Enter, F3, Shift+F3 | Find, next match, next and previous match |
| Ctrl+R, Ctrl+Shift+R | Turn this page right or left while reading |
| Ctrl+wheel, Ctrl+plus, Ctrl+minus, Ctrl+0 | Zoom, fit width |
| Up, Down | Scroll |
| Left, Right | Previous or next page. Scroll sideways when the page is wider than the window |
| Page Up, Page Down, Space, Shift+Space | A window further. Turns the page when the whole page is in view |
| Home, End | First and last page |
| F11 | Full screen |
| Ctrl+B | Add a bookmark here |
| Alt+Left | Back, after a link or bookmark |
| V, E, H, P, R, T, W, X | Select, edit text, highlight, pen, box, text, cover, redact |
| U, K, N, S, M, A | Underline, strikethrough, note, stamp, measure distance, measure area |
| Delete | Delete the chosen annotation |
| Enter, Escape | Finish or cancel editing a line |

## How it works

- `src/main.rs`: the document and the page view, using egui, drawn with DirectX 12.
- `src/tabs.rs`: the tabs around the documents, and PDFs handed over by a second start.
- `src/ui.rs`: the bars and panels around the page. `src/icons.rs`: the icons, drawn as lines.
- `src/engine.rs`: background page drawing and text positions, using hayro.
- `src/edit.rs`: changes to the PDF, using lopdf.
- `src/retype.rs`: changes text already in a page.
- `src/redact.rs`: deletes marked content and checks the result.
- `src/store.rs`: remembered places. `src/update.rs`: updates from GitHub. `src/uninstall.rs`: lists an installed Folio in Windows, and removes it.
- `setup/`: the setup program, with the packed `folio.exe` inside. Build both with `FOLIO_ID` set to another name, such
  as `FolioTry`, to try the setup next to a real Folio: that copy has its own entries, icons and list of places.
- `src/links.rs`: reads links and bookmarks. `src/outline.rs`: changes bookmarks.
- `src/notes.rs`: annotations that can be chosen, moved and rewritten, stamps and measuring.
- `src/running.rs`: headers, footers, numbers and watermarks. `src/protect.rs`: passwords.
- `src/compare.rs`: compares two versions. `src/certify.rs`: signs with a certificate and checks signatures, using Windows.
- `src/forms.rs`: reads and fills in form fields. `src/sign.rs`: forms and signatures in the window.
- `src/dialogs.rs`: the print, OCR and convert dialogs. `src/pick.rs`: the page choices they share.
- `src/print.rs`, `src/ocr.rs`, `src/convert.rs`: the work behind each dialog.
- `src/word.rs`: finds pictures, drawings and tables for Word. `src/layout.rs`: finds columns, lines and paragraphs.
  `src/fonts.rs`: picks similar fonts. `src/docx.rs`: writes the Word file.
- `src/tests.rs`: page, annotation and text checks, plus simulated mouse and keyboard use.

Text added with the Text tool uses Helvetica and Western European characters; other characters become `?`.

## License

Folio is open source under the [MIT license](LICENSE). [THIRD-PARTY.txt](THIRD-PARTY.txt) holds the licenses of the
packages and fonts it is built from. `assets/make_notices.py` writes that file again when they change.
