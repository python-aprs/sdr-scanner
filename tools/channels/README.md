# Repeater list importer

`import_repeaters.py` turns coordinator exports into band-profile repeater
entries for `config/*.toml`. Each repeater becomes two slots: its output and
its input (output + offset), so the scanner records the stations keying the
repeater as well as the repeater itself.

Inputs:

- **WWARA** (Washington): the CSV export from wwara.org. Has coordinates and
  per-mode flags, so it is filtered by distance from the site.
- **ORRC** (Oregon): `ORRC_Coordinations.xls` from orrc.org (an HTML table
  despite the extension). No coordinates or mode flags, so it is filtered by
  Region number and the ARRL_Region text, and the tone/mode are parsed from
  the ARRL_Code column.

- **RepeaterBook** (optional): a JSON export made by hand on the website
  (proximity search, Export, JSON; it carries no status field, so limit the
  search to on-air repeaters). By default it only fills in tones the
  coordinator lists leave out (same call on the same output);
  `--repeaterbook-all` also adds on-air repeaters only RepeaterBook lists,
  filtered by distance like WWARA. A tone a coordinator lists is never
  replaced, and `--tone` beats both.

RepeaterBook's data may be shown, with a link to the listing, but not passed
on. So nothing made from it goes in this repository (`.gitignore` skips
`repeaterbook/` and `*repeaterbook*.toml`), and the scanner's Download and
`scanner config export` leave those repeaters out. Repeaters from it exist only
in a scanner's own channel list, shown in detail to people who are logged in.

Nothing here calls RepeaterBook's API: it approves each application for itself,
and this one hasn't asked. Save the website's export as `repeaterbook/*.json`.

Make the Rainier entries. 2 m comes from RepeaterBook, into a file that stays
out of git; 70 cm from the coordinator lists, into the bottom of
`config/rainier.toml`:

```sh
python3 tools/channels/import_repeaters.py --repeaterbook repeaterbook/rainier.json --repeaterbook-all \
    --lat 46.089 --lon -122.936 --radius-km 100 --band 2m --profile rainier-2m --exclude NM7R@147.18 -v > rainier-2m-repeaterbook.toml
python3 tools/channels/import_repeaters.py --wwara WWARA-rptrlist.csv --orrc ORRC_Coordinations.xls \
    --lat 46.089 --lon -122.936 --radius-km 100 --band 70cm --profile rainier-70cm -v > /tmp/70cm.toml
```

Load each into the scanner's channel list: on the Channels page ("Load or
download the list"), or with `scanner config import <file> <recordings
folder>` and a restart. A new scanner needs the RepeaterBook file loaded this
way too, since `rainier.toml` has none of it. Updating replaces names and
tones people have corrected there with the file's, so look through the changes
it shows, or choose to only add new ones.

Frequencies the lists miss (N7DEM 145.13, 146.415) live in
`config/rainier-custom.toml`, which `rainier.toml` pulls in with
`include = ["rainier-custom.toml"]`. A regeneration doesn't touch it. Its
channels, repeaters and lockouts add to the same-named profiles; settings
such as `span` stay in the main file.

Rules:

- Simplex entries (input = output) are skipped; list those as channels.
- Entries sharing an output frequency (a linked multi-site system, the same
  machine in both lists, or frequency reuse on opposite sides of the river)
  are merged into one slot, named after the first. Each distinct
  call becomes one of the entry's `sites`, with its own tone, and the
  scanner names each recording on that slot after the site whose tone it
  carried (on 145.45, `118.8` is W7BU and `110.9` is KB7CNN). With no tone, or a
  tone no site lists, the recording goes by the first.
- A site's `tone` is its access tone, which stations send on the input. A
  repeater that transmits a different tone on its output gets `tone_out`
  (from WWARA's CTCSS_OUT or RepeaterBook's TSQ). Output recordings are
  matched on what the repeater transmits, input recordings on the access
  tone. If two sites transmit the same tone, output recordings go by the
  first of them, and only the input can tell them apart.
- Where the lists leave a tone out or get it wrong, give it with
  `--tone CALL@MHZ=TONE[/OUT]` (CTCSS Hz, or `D023` for DCS, e.g.
  `NM7R@147.18=82.5/103.5`). A shared output with a site that still has no
  tone is flagged in a comment.
- `--exclude CALL@MHZ` drops a repeater from every list, for a wrong listing
  or a site sharing an output that doesn't reach this one. The Rainier 2 m
  list uses `--exclude NM7R@147.18`: NM7R Megler Mtn doesn't make it here,
  and it transmits the same 103.5 as W7LT Mt Scott, so 147.18 is W7LT alone.
  (From the coordinator lists, add `--tone W7LT@147.18=103.5`, since ORRC
  lists no tone for W7LT.)
- After `scanner config import`, `scanner config retag config/rainier.toml
  <recordings folder>` renames recordings already made to the new names (`-n`
  to preview). Loading the file on the Channels page does that by itself.
- Repeaters with FM are `mode = "nbfm"` (narrow FM gets 11 kHz / 2.5 kHz);
  digital-only ones get their digital mode, and `record = false` unless the
  scanner decodes it (DMR does; `--record-digital` records the rest too).

## Quiet repeater pairs

`quiet_pairs.py` lists band-plan repeater pairs that might be free for a new
repeater: no listed repeater within 7.5 kHz (`--guard`) of either side, and
little or nothing recorded on either side. It reads the recordings index
(`index.sqlite`, read-only, so it can run against a live scanner) and the
config's repeaters (every profile, includes too).

```sh
python3 tools/channels/quiet_pairs.py ~/out --config config/rainier.toml --days 14
python3 tools/channels/quiet_pairs.py ~/out --repeaterbook repeaterbook-100mi.json --all --csv > pairs.csv
```

- The plan is the PNW 2 m one (`--plan pnw-2m`): outputs 145.11-145.49 and
  146.62-146.98 MHz with -600 kHz inputs, 147.00-147.38 MHz with +600 kHz,
  every 20 kHz. `--segment FIRST:LAST:STEP_KHZ:OFFSET_KHZ` gives your own.
- `--wwara`, `--orrc` and `--repeaterbook` add those lists' repeaters at any
  distance: coordination reaches further than the scanner hears, and the
  config only holds the ones within 100 km.
- Each side shows transmissions and airtime within 5 kHz (`--match`),
  packets, the days it was heard on, and the busiest neighbour one plan step
  away. Notes flag sides the scanner can't hear (outside the span, in a
  lockout or a non-FM segment) and listed repeaters on a splinter (10 kHz)
  next to a side.
- The header says how many hours of the window had any recording; if the
  scanner was off much of the time, silence means little.

Quiet at one antenna is a first cut, not a coordination: check with the
coordinator before using a pair.

Tests: `python3 -m pytest tools/channels/tests`.
