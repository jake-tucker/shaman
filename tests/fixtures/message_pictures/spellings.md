Every spelling of a picture's name that ADR-0086 reads, or must not, in one Message. The
Server and the desktop app's view read it to the names in `spellings.names.json`, in the
order they are taken: every image first, in the order written, then the links and code spans.

These links come before every image below, more of them than the cap, and are taken after the
images: [1](links/01.png), [2](links/02.png), [3](links/03.png), [4](links/04.png),
[5](links/05.png), [6](links/06.png), [7](links/07.png), [8](links/08.png), [9](links/09.png),
[10](links/10.png), [11](links/11.png), [12](links/12.png), [13](links/13.png),
[14](links/14.png), [15](links/15.png), [16](links/16.png), [17](links/17.png).

A destination in angle brackets with spaces: ![login flow](<design notes/login flow.png>)

A percent-encoded relative one: ![monthly revenue](design%20notes/monthly%20revenue.png)

A `file:` URL: ![dependencies](file:///tmp/acme/deps.png), and one naming `localhost`:
![localhost](file://localhost/tmp/acme/local.png)

A path under `/private/tmp`: ![screenshot](/private/tmp/acme/shot.png)

An image and a link naming one file: ![architecture](docs/architecture.png), which
[the link](docs/architecture.png) names again.

A link's destination: [revenue](/Users/reader/acme/docs/revenue.png "the revenue chart")

A link whose label is a code span: [`docs/chart.png`](docs/chart.png)

A code span that is a path: `exports/monthly_revenue.png`, one with white space at its ends:
` exports/padded.gif `, and one holding a path among other words: `open exports/q3.png`

A name ending in capitals: `shots/Final.PNG`

Names ending in nothing the rule tries: `docs/notes.txt`, [the spec](docs/spec.pdf), `docs/png`

From home: `~/Pictures/team-photo.jpg`, and from another user's: `~reader/Pictures/team.jpg`

A name with no directory: `revenue.png`

A reference-style image: ![reference][chart], and a backslash escape: ![escaped](docs/a\_b.png)

An address on the web and a `data:` URL: ![web](https://example.com/web.png)
![inline](data:image/png;base64,iVBORw0KGgo=)

A path bare in prose: docs/bare.png, and /tmp/acme/bare.png.

An image with a bare space, which is no image: ![login flow](design notes/login flow.png)

```
A fenced block: ![fenced](fenced/a.png) and `fenced/b.png`
```

    An indented block: ![indented](indented/a.png) and `indented/b.png`

[chart]: docs/reference.png
