# brief

## the product
a keyboard-first desktop mail client for one person with eight accounts (work gmail, personal gmails, two university outlooks). he comes to clear the inbox fast and to read long threads properly.

## the feeling
quiet, lettered, exact. mail is correspondence, so reading should feel like a letter and triage should feel like sorting a desk, not operating a dashboard.

## direction
**native material + editorial.** the window is the inside of an envelope: a security-tint lining printed in one ink on the window stock, with white sheets of paper lying on it. each account has its own lining (pattern + ink), so the room you are in is the account you send from. the reader is set like a letter in a serif.

not an attractor: it is light but not warm paper (neutral stock, no ember, no dither field), and the dark variant is warm charcoal tweed with cream ink, not graphite with a blue accent.

references and the principle taken from each:
- **ghostty**: the product is made of its own medium. mail's medium is paper, ink and envelopes.
- **natural**: identity carried by a colour swatch, not an illustration. here: account stamps.
- **palladium / stripe press**: the content is treated as serious. the thread title and prose get the best type on the screen.
- **exo** (his stated inspiration): one-line rows, splits with counts, a right-hand reading pane. structure only.

## primary sources
looked at before building:
- early v1 prototype stills: what not to do (card clutter, boxed threads).
- exo's readme hero screenshot: row anatomy and pane layout.
- rune's README: `Pixels`, `Shape::fill_svg`, shadows, radii, what a 120hz layout spring can retarget.

**unproven, do before shipping:** i drew the nine linings from memory of security-envelope tints. collect real scans (envelope-lining collections, bank and airmail envelopes, a seigaiha pattern sheet) and redraw against them. the patterns are one function each in `field.rs`.

## identity
- **palette**: stock `#F5F5F3`, sheet `#FEFEFC`, ink `#17181C`, two quieter inks. dark: stock `#0E0D0C`, sheet `#1A1917`, ink `#ECEAE4`. **colour means which account, and nothing else.** "all inboxes" is undyed grey. unread is a filled dot in the account's ink, read is a small faint one. no other accent exists.
- **type**: inter for ui (13pt rows, tabular figures for times and counts). source serif 4 for the letter (16.5/27 on a 600pt measure), titles (25 to 30pt), and in italic for the app's own asides ("today", "new since tuesday", "vie added cassie"). commit mono only on keycaps.
- **shape**: sheets radius 12 with a hairline and a soft two-layer shadow, controls radius 8, rows 38pt on a rounded highlight. no dividers between rows, one hairline under the splits.
- **texture**: the lining, drawn analytically into device pixels with a little paper grain. full strength where nothing is written (gutters, the foot of the rail), 38% behind the rail's text. it appears in three places: the window frame, the account stamps, and the pocket around the composer, which is lined with the sending account so you see who you are before you send.
- **motion** (specced, not in the stills): `glide` 90ms critically damped for the cursor, `fold` 180ms for rows and messages opening and closing from measured height, `dye` 400ms for the lining changing ink and pattern on account switch. reduced motion snaps the first two and keeps a 150ms fade on the third.
- **voice**: lowercase and plain. "synced 12 seconds ago", "new since tuesday", "5 earlier".

## hierarchy
- **inbox**: subject first (always the darkest text on a read row), sender second (weight carries unread), snippet third in quiet ink on the same line. time and thread count recede to the right edge. account is one dot.
- **thread**: the newest unread message, in natural order after what came before it. earlier messages fold to their first sentence. names hang in the margin. the spine on the right says where you are and what is new.
- **html mail**: the sender's design, untouched. the whole sheet takes the email's own outer background and ink, in light or dark, so there is never a rectangle inside a rectangle.

## not parc
closest existing project: parc (light, paper, daily-use).
1. neutral cool-white stock and an undyed frame, where parc is warm off-white stepped surfaces.
2. eight account inks that only ever mean identity, where parc has one ember accent meaning alive or yours.
3. a static printed lining that marks whose mail this is, where parc has a live dither field on surfaces that take input.
