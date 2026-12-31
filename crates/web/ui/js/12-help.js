// The Help and What's new pages.
// One part of /assets/app.js: see APP_JS in crates/web/src/ui.rs.

// ----- Help -----
/** Text with a little markup, as nodes: **bold**, `code` and
 * [text](href). Only for the fixed text below: nothing from the server
 * goes through it. Links outside the app open in a new tab. */
function rich(s) {
  const out = [];
  const re = /\*\*([^*]+)\*\*|`([^`]+)`|\[([^\]]+)\]\(([^)]+)\)/g;
  let i = 0;
  for (let m = re.exec(s); m; m = re.exec(s)) {
    if (m.index > i) out.push(s.slice(i, m.index));
    if (m[1]) out.push(h('strong', {}, m[1]));
    else if (m[2]) out.push(h('code', {}, m[2]));
    else {
      const ext = /^https?:/.test(m[4]);
      out.push(h('a', { href: m[4], target: ext ? '_blank' : null, rel: ext ? 'noopener' : null }, m[3]));
    }
    i = m.index + m[0].length;
  }
  if (i < s.length) out.push(s.slice(i));
  return out;
}

/** One block of help text: a string is a paragraph; {h} a subheading,
 * {ul} a list, {dl} terms and what they mean, {tip} a call-out. */
function helpBlock(b) {
  if (typeof b === 'string') return h('p', {}, rich(b));
  if (b.h) return h('h3', {}, b.h);
  if (b.ul) return h('ul', {}, b.ul.map((li) => h('li', {}, rich(li))));
  if (b.dl) return h('dl', {}, b.dl.flatMap(([t, d]) => [h('dt', {}, rich(t)), h('dd', {}, rich(d))]));
  if (b.tip) return h('p', { class: 'help-tip' }, rich(b.tip));
  return null;
}

/** A small "?" link to a Help section, for page titles. */
function helpLink(section) {
  return h('a', { class: 'help-q', href: `#/help?s=${section}`, title: 'Help for this page', 'aria-label': 'Help for this page' }, '?');
}

const HELP = [
  {
    id: 'start', title: 'Getting started',
    blocks: [
      'This scanner watches a whole band at once (2 m on this site) with one software-defined radio. Every time someone transmits on a channel it records that transmission as its own file, tags it with what it could decode (tone, DTMF digits, Morse ID, digital radio ids) and puts it on these pages, usually within a second.',
      { dl: [
        ['[Live](#/live)', 'The spectrum and waterfall, what is on the air right now, live audio and the newest recordings.'],
        ['[Recordings](#/recordings)', 'Every transmission recorded, with filters, a timeline, and conversations grouped as QSOs.'],
        ['[Nets](#/nets)', 'Scheduled nets, and what was heard each time one was due.'],
        ['[Data](#/data)', 'What was decoded: APRS and other packets, Winlink mail, slow-scan TV pictures and FT8.'],
        ['[Channels](#/channels)', 'Every frequency the scanner watches: repeaters, simplex channels and the grid between them.'],
        ['[Account](#/account)', 'Log in, sign up where that is open, and change your password.'],
        ['[Admin](#/admin)', 'For whoever runs the scanner: users and what they may do, storage and data use.'],
      ] },
      { h: 'What visitors can see' },
      'The operator chooses what visitors can see and do, and what an account adds to that. Tabs and buttons you don’t have aren’t shown, and a link to one says so. If something here isn’t on your pages, that is why.',
      'The scanner sits on a small uplink with a monthly data cap, so visitors and most accounts share a monthly data allowance. Close to the limit the spectrum slows to one frame a second; once it is used up, live audio, recordings and the spectrum stop until the date shown in the banner. The operator can take accounts out of it.',
      { tip: 'Each page has a **?** next to its title that opens its part of this help. [What’s new](#/news) lists features as they arrive.' },
    ],
  },
  {
    id: 'live', title: 'Live page',
    blocks: [
      'The row of numbers at the top is the radio’s health: the source and centre frequency, uptime, how much of one CPU core the signal processing uses (**DSP load**), samples the radio dropped (yellow when any were lost), and how many transmissions it has recorded since it started.',
      { h: 'Spectrum and waterfall' },
      'The spectrum is the signal level across the whole band right now; the waterfall under it is the same thing scrolling down over time, brighter where it is stronger. Channels on the air are shaded and labelled on the spectrum.',
      { ul: [
        '**Range** sets how many dB the display covers; **Rate** sets frames per second (lower saves data on a phone).',
        'Hover (or on a phone, press and hold, then drag) for a crosshair that reads out the frequency, the level and the signal’s peak there, and on the waterfall the time that row arrived. Times also run down the waterfall’s edge.',
        '**Click the spectrum** to open recordings on that frequency. **Click the waterfall** to open recordings on that frequency from ten minutes either side of that moment, with the call nearest the click picked out.',
        'The waterfall is kept in your browser, so it is still there after a reload or a visit to another page. A gap in its time labels is a stretch when the page wasn’t open.',
        'Decoded packets pop up under the spectrum for a few seconds. Click one to go to the [packet list](#/data?view=raw).',
      ] },
      { h: 'On the air now' },
      'One row per channel with a signal. A row stays for 5 seconds after the signal ends (its dot dims and it counts “X s ago”) so short exchanges don’t flicker. Rows are in the order they were first heard.',
      { ul: [
        'The **frequency** links to that channel’s recordings; the **name** under it links to the channel on [Channels](#/channels).',
        'The badge is the mode heard: FM, Packet, DMR, C4FM (System Fusion), D-STAR, USB/LSB, CW. The bar is the signal-to-noise ratio.',
        'The headphone and **Mute** buttons control live audio: see [Live listening](#/help?s=listen).',
      ] },
      'Under it, **Latest recordings** lists the newest calls. Play one and Previous/Next in the player walk through that list.',
    ],
  },
  {
    id: 'listen', title: 'Live listening',
    blocks: [
      'Live audio streams what the scanner is receiving, as it receives it. Choose how much you hear with the buttons above **On the air now**:',
      { dl: [
        ['**Selected**', 'Only channels you pinned. Nothing plays until you pin one.'],
        ['**Best**', 'One transmission at a time: the strongest one on the air that you haven’t muted.'],
        ['**All**', 'Everything on the air that you haven’t muted, mixed together.'],
      ] },
      { ul: [
        'The **headphone** button on a row cycles **pinned** (always plays, even in Selected) → **muted** (never plays) → back to normal.',
        'The **Mute** button on a row mutes just that channel. It only affects you, in this tab; it doesn’t stop the scanner recording it. To stop a channel for everyone, someone with that permission locks it out on [Channels](#/channels).',
        'The **speaker** next to the mode buttons mutes all live audio in this tab; the slider beside it is the live volume.',
        'Pins, mutes and the mode belong to this browser tab, so two tabs can listen to different things. They survive a reload.',
        'Packet bursts (the APRS screech) are muted automatically.',
        'If the computer sleeps, live audio picks up at what is on the air now. What you missed isn’t played late; find it under Recordings.',
      ] },
      { tip: 'Browsers won’t play sound until you have clicked something on the page. If you see **Resume audio**, click it.' },
    ],
  },
  {
    id: 'player', title: 'Player bar',
    blocks: [
      'Playing a recording opens the player bar at the bottom of the window. It stays open as you move between pages.',
      { ul: [
        '**Previous** (older) and **Next** (newer) step through the list you started from: the Recordings table as filtered, Latest recordings, or a QSO. The bar says which (“Previous and next follow: …”).',
        '**Autoplay** plays the next (newer) call when one ends, so you can catch up on a channel hands-free.',
        'The volume slider is for recordings; live audio has its own.',
      ] },
      { h: 'Live calls in the player' },
      'While live audio plays, the calls on the air show at the top of the player bar with the same headphone, Mute and signal controls as **On the air now**. A live call pauses the recording you were playing (“Playback disabled while streaming”), and the recording picks up again a moment after the live audio stops. **Mute live** silences live audio in this tab so the recording carries on.',
    ],
  },
  {
    id: 'recordings', title: 'Recordings',
    blocks: [
      'Every transmission the scanner heard, newest first, grouped by day. New calls appear at the top as they are recorded. Click a row (or its ▶) to play it.',
      { h: 'Filters' },
      { dl: [
        ['Channel / Frequency / Within', 'A named channel, or any frequency with a tolerance (±5 kHz up to ±1 MHz to see a whole stretch of band).'],
        ['Since', 'Only calls after this time. The timeline sets an end time too when you zoom it.'],
        ['Min length', 'Skip kerchunks and short noise: only calls at least this many seconds long.'],
        ['Tone', 'The CTCSS tone (`100.0`) or DCS code (`D023N`) heard on the call.'],
        ['DTMF', 'Touch-tone digits heard on the call, or `any` for calls with any DTMF.'],
        ['CW', 'Morse text heard, such as a repeater’s ID, or `any`.'],
        ['Talkgroup / Radio ID / Callsign', 'Digital calls: the DMR talkgroup (or the radio a private call went to), the calling DMR radio id, or the calling callsign (System Fusion, D-STAR, or DMR by the ids registered to it).'],
        ['Starred only', 'Only recordings that were starred.'],
      ] },
      '**Clear** drops every filter. Filters live in the page address, so the browser’s back button and bookmarks work.',
      { h: 'In each row' },
      { ul: [
        'Time, frequency and channel. Under the channel: the mode for SSB, a CW ID, or a digital call’s details (talkgroup, callsign, radio id).',
        'Tone, DTMF digits, how long the audio is, and the peak signal-to-noise ratio.',
        '**WAV** downloads the recording. DMR calls also have **AMB**, the raw voice frames, for decoding with other software.',
        'A ★ marks a starred recording. Starred recordings are never deleted to make room.',
      ] },
      { h: 'Admins' },
      { ul: [
        'Click ☆ to star a recording and keep it; click ★ again to unstar it.',
        '**Delete** removes a recording for good. It asks once more first.',
      ] },
      'The table loads 100 at a time; **Load older** gets more. When the list was opened around an older call (from the timeline or a link), **Load newer** fills in up to now.',
    ],
  },
  {
    id: 'timeline', title: 'Timeline',
    blocks: [
      'Above the recordings and the packets, the timeline draws every call (or packet) that matches the filters: time runs across, frequency runs up, and each bar is as long as the call. Calls on different bands, such as 2 m and 70 cm, are drawn one band above the other, each on its own scale. Without a Since filter it shows the past three days.',
      { ul: [
        '**Hover** a call to see its frequency, channel, time and length at the top of the panel.',
        '**Click** a call to play it (on Data, to show that packet in the table). If it isn’t loaded in the table yet, the table loads the calls around it.',
        'Where calls are too close to tell apart they merge into one mark. Click it to **zoom in** on that stretch.',
        '**Drag** across the chart to zoom to that time range. **Show all times** zooms back out.',
      ] },
    ],
  },
  {
    id: 'qso', title: 'Conversations (QSOs)',
    blocks: [
      'Turn on **Group by QSO** on Recordings to see conversations instead of single calls. A QSO is a run of transmissions (overs) on one frequency, or on linked frequencies such as a repeater’s input and output, each within a minute of the last.',
      { ul: [
        'Play a QSO and it plays straight through as one track with the quiet between overs left out. The seek bar covers the whole conversation.',
        '**Hide orphans** (on by default) leaves out lone transmissions: kerchunks, IDs, tests and calls nobody answered.',
        '**Calls** expands a QSO to its overs. ▶ on an over plays the QSO from there.',
        'When the same over was heard on more than one frequency (a repeater’s input and output, say), the strongest copy plays. Pick another frequency on that over to hear its copy instead.',
      ] },
      { h: 'Transcripts and summaries' },
      { ul: [
        'With that permission you can **Transcribe** a QSO (or a single recording): speech to text for each over. **Transcribe the rest** also transcribes new overs while the conversation goes on.',
        'The transcript shows under each over and as captions in the player while the QSO plays.',
        '**SRT** downloads the transcript as subtitles timed to the QSO played straight through. A transcribed recording has its own SRT download too.',
        'With that permission you can **Summarize** a transcribed QSO: a short overview of who was on and what about.',
      ] },
      { tip: 'Speech to text is automatic and makes mistakes, especially with callsigns and weak signals. Check the audio before you rely on it.' },
    ],
  },
  {
    id: 'nets', title: 'Nets',
    blocks: [
      'A net is a scheduled gathering on the air, usually with a net control station taking check-ins. [Nets](#/nets) lists the ones known here, and what the scanner heard each time they were due over the last five weeks.',
      { dl: [
        ['Known nets', 'Nets someone has named, the next one first.'],
        ['Might be nets', 'Found in the recordings: the same channel is in conversation at the same time on the same weekday, at least three weeks and three times in four. Some are nets, others are friends who meet every week.'],
        ['The squares', 'One for each time it was due, oldest first. Filled: heard. Half filled: only a few calls. Empty: nothing heard. Dashed: the scanner wasn’t recording.'],
      ] },
      { h: 'Finding one you missed' },
      { ul: [
        'Open a net to see its sessions one above the other on the same time scale. The two lines mark when it is due and when it usually ends.',
        '▶ plays a session straight through with the quiet left out. Click anywhere on its bars to start from there.',
        '**Calls** lists each call, with what was said where it has been transcribed.',
      ] },
      { h: 'With permission' },
      { ul: [
        '**Save as a net** gives a find its name; **Not a net** takes it off the list. **Transcribe opening** turns the first two minutes into text, which is usually enough to tell what it is.',
        '**Transcribe each session automatically** transcribes a net as it is heard, up to its usual length. Each one costs money and data, so the page shows about how much audio a week it sends.',
      ] },
    ],
  },
  {
    id: 'data', title: 'Data',
    blocks: [
      'The **Data** page has everything the scanner decoded that isn’t voice. **All** lists it together, newest first. There are far more APRS packets, other packets and FT8 messages than anything else, so those are counted in one line for each stretch between two other entries. **Show packets** lists them in place.',
      { ul: [
        'The chart on top has a row for each kind over the last 24 hours, or the time you filter by. A brighter mark means more was heard. Click a name to go to its view.',
        '**APRS**, **Winlink**, **Pictures** and **FT8** each show one kind. **Raw** lists every packet, those that carry Winlink mail included, and with **Sent with** set to VARA FM, every VARA link. **Unidentified** has what sounds like data but couldn’t be read.',
        'The filters stay as you go from one view to another.',
        'Pictures, VARA and Modem73 are decoded from the recordings a little after they were heard, when the scanner has time. While some are waiting, the page says how many and how far behind it is.',
      ] },
    ],
  },
  {
    id: 'pictures', title: 'Pictures (SSTV)',
    blocks: [
      'Slow-scan TV sends a picture as sound, over half a minute to a few minutes. The scanner looks for one in every FM and SSB recording and shows it on [Pictures](#/data?view=pictures). It reads the Robot, Scottie, Martin, PD and Wraase SC2 modes.',
      { ul: [
        'Click a picture for its full size. **Play sound** plays what it was sent as.',
        '**First 60%** means the signal ended or was lost before the picture did. The rest is left grey.',
        '**92% received** means a weak signal dropped out now and then, and the picture was put together from what was heard. Missing lines are grey.',
        'On [Recordings](#/recordings), a recording that holds a picture says so and links to it.',
        'A picture is deleted together with its recording when space runs out, unless the recording is starred.',
      ] },
    ],
  },
  {
    id: 'modems', title: 'VARA and Modem73',
    blocks: [
      'VARA FM and Modem73 are data modems that stations use in place of 1200 baud packet radio, mostly to pass Winlink mail. The scanner recognizes both in its FM recordings and reads them once the frequency has been quiet for half a minute, so that a whole session is one entry.',
      { ul: [
        'Winlink mail sent with them is listed with the rest under [Winlink](#/data?view=winlink). **Sent with** there, and under **Raw**, shows only one kind.',
        '**Show what was sent** opens a VARA link as a conversation. **[part missing]** stands for what was too damaged to read.',
        'A VARA link can only be read from its first call on. One whose start wasn’t heard is listed as **Not decoded**.',
        'VARA FM wide needs a channel recorded with wide audio, an option in the scanner’s config file.',
      ] },
    ],
  },
  {
    id: 'unidentified', title: 'Unidentified data',
    blocks: [
      '[Unidentified](#/data?view=unidentified) lists signals that sound like data but that the scanner couldn’t read: at least 4 seconds at a steady level, and neither hiss, a plain tone, Morse nor touch tones. What was heard within half a minute on one frequency is one entry.',
      { ul: [
        '**Play sound** plays the first recording of it. The range in Hz says how low and how high it sounded, which helps to tell what it was.',
        'It can be wrong. Music or a noisy signal may end up here, and very narrow modes such as PSK31 are missed.',
        'A slow-scan TV picture too weak or too short to draw may show up here too.',
      ] },
    ],
  },
  {
    id: 'packets', title: 'APRS and packets',
    blocks: [
      'The scanner decodes 1200 baud AX.25 packets on the APRS and packet channels (such as 144.39). [Raw](#/data?view=raw) lists each one as `SOURCE>DEST,PATH:info`, newest first, and new packets appear as they arrive. [APRS](#/data?view=aprs) lists only those sent to everyone, without the ones two stations exchange in a connection.',
      { ul: [
        'Filter by **Channel** or frequency, **Since** and **Until**, and **Contains**: text anywhere in the packet, any case, such as a callsign. Matches are highlighted.',
        'The timeline above shows each packet as a dot. Hover for the packet, click to pick it out in the table, drag to zoom.',
        'Click a row to select it; the selection is kept in the address so **Copy link** shares it.',
        'Stations in a connection also send packets without text. Those say what they are: connect, ack, disconnect.',
      ] },
    ],
  },
  {
    id: 'winlink', title: 'Winlink mail',
    blocks: [
      'Winlink carries email over radio. Stations pass it to a gateway in numbered packets, compressed but not encrypted, so the packet list shows it as gibberish. [Winlink](#/data?view=winlink) puts each session back together and shows the messages: who they are from and to, the subject, the text and any attachments.',
      { ul: [
        '**Complete** means every byte was received and the checksum is right.',
        '**First 70%** means the scanner missed a packet. The compression builds on everything before it, so a message can only be read up to the first gap. If the stations carry on with the message in a later session, what was heard there is added.',
        '**Contains** looks through callsigns, subjects and the text of the mail.',
        'Most sessions are a station checking for mail and finding none. Tick **Show sessions without mail** to list those too.',
      ] },
      'An AllStar node next to the scanner can be a Winlink gateway itself, for packet stations or for ones that use VARA FM (narrow) or Modem73, one kind at a time. Whoever may give the node commands turns it on from the [Node](#/node) page. The node then says which mode is active and its ID once, and makes no announcements of its own until the gateway is off. Its VARA and Modem73 sessions show up here once their recordings have been decoded.',
    ],
  },
  {
    id: 'ft8', title: 'FT8',
    blocks: [
      'FT8 messages decoded on 144.174 MHz, grouped by 15-second slot. CQ calls are green.',
      { dl: [
        ['dB', 'Signal-to-noise ratio, as FT8 software reports it.'],
        ['DT', 'Time offset in seconds.'],
        ['Hz', 'Audio frequency within the FT8 passband.'],
        ['Grid', 'The Maidenhead locator, when the message has one.'],
      ] },
      'Click a callsign in a message, or type one in the search box, to see only messages from or to that station.',
      'Someone who may change channels can switch **Decode FT8** off, which locks the FT8 channel out until it is switched back on.',
    ],
  },
  {
    id: 'node', title: 'AllStar node',
    blocks: [
      'The **Node** page shows the AllStarLink node next to the scanner, when the scanner watches one. It reads the node over Asterisk’s manager interface, so it shows only while Asterisk is running.',
      { dl: [
        ['Transmitting', 'The node’s radio is on the air. On this simplex node that is audio from a linked node (named under **From**), or its own ID and announcements (**ID / telemetry**).'],
        ['Receiving', 'Someone local is talking to the node on its frequency; their audio goes out to the links.'],
        ['Linked nodes', 'Nodes connected to this one right now: **Transceive** links carry audio both ways, **Monitor** links only listen. **Talking** marks the link sending audio now. Nodes connected through them are listed below the table.'],
        ['Overs', 'One keyup each. The counts and talk time on top cover the last hour, day and week.'],
      ] },
      'The charts show seconds on the air per hour (last 24 hours) and per day (last 14 days), red for transmitting and green for receiving. Hover a bar for its counts.',
      { tip: 'History starts when the scanner first connects to the node and is kept for 90 days.' },
    ],
  },
  {
    id: 'codes', title: 'Node commands and one-time codes',
    blocks: [
      'If you have been given commands, the **Node** page has a button for each, such as linking to another node, grouped by what they are for. Each command is its own permission.',
      { h: 'From a radio' },
      'Anyone can hear the tones you key, so commands that need protecting take a code that works once. Set yours up on [Account](#/account) with an authenticator app, then key `*88`, the code, and the command: `*88 123456 32560` links to node 2560. **From a radio** on the Node page lists the commands you have.',
      'The first digit is the kind of command:',
      { dl: [
        ['1, 2, 3', 'Unlink, listen to or link to a node: the digit, then the node number.'],
        ['6', 'The phone patch: 6, then a speed dial. **From a radio** lists the speed dials if you may use it.'],
        ['7', 'Announcements and status, such as the ID, the time and the reports.'],
        ['8', 'Data modes. `*80` turns any of them off.'],
        ['9', 'The voice assistant and echo mode. `*90` turns the assistant off.'],
      ] },
      { ul: [
        'The app shows a new code every 30 seconds. One just before or after still works, but not one older than the last you used.',
        'Backup codes are for when you don’t have the app, or the node says its clock isn’t set. Use them in order, each once.',
        '“Not allowed” means the code was right, but that command isn’t one of yours. The code is used up.',
        'After 5 wrong codes in a row, from anyone, none work for 5 minutes, and longer each time.',
        'If you lose your phone, turn your codes off on Account, or ask the operator to.',
      ] },
    ],
  },
  {
    id: 'sites', title: 'Several sites',
    blocks: [
      'One scanner can be the way in to others, at other places or on other bands. When there are any, a list next to the name at the top says which one the pages are about. Every page works for each of them, and an address says which site it belongs to.',
      { dl: [
        ['All sites', 'What each site is hearing now, and everyone’s latest recordings on one [timeline](#/help?s=timeline) and in one list. The name of a site leads to the recording on its own page, with its transcript and the filters.'],
        ['Away', 'A site whose connection is down goes on recording by itself. What it had heard until then can still be searched here, and what it hears meanwhile follows when it is back. Its live page and its node need the connection.'],
        ['Sound', 'A recording’s sound is fetched from the site when it is first played, so that takes a moment longer.'],
        ['Accounts', 'Your account, what you may do and your one-time codes are the same at every site. They are changed only at the main one.'],
      ] },
    ],
  },
  {
    id: 'modes', title: 'What gets decoded',
    blocks: [
      'Every FM channel is checked for digital and packet signals, so a channel listed as FM can still show a DMR or packet call. What the scanner finds is tagged on the recording and can be searched on [Recordings](#/recordings).',
      { dl: [
        ['CTCSS / DCS', 'The sub-audible tone or digital code on an FM call. On a frequency shared by more than one repeater, the tone tells them apart and the recording is named for the right one.'],
        ['DTMF', 'Touch-tone digits keyed during a call.'],
        ['CW', 'Morse code in a recording, usually a repeater’s ID.'],
        ['DMR', 'Calls per timeslot with the calling radio id and talkgroup. Radio ids are looked up to callsigns and talkgroups to names (PNWDigital and BrandMeister).'],
        ['System Fusion (C4FM), D-STAR', 'Calls with the calling callsign.'],
        ['SSB', 'Upper and lower sideband on the SSB parts of the band. Its frequency is the suppressed carrier, as on a radio’s dial.'],
        ['Packet (AX.25)', 'APRS and other 1200 baud packets: see [APRS and packets](#/help?s=packets).'],
        ['SSTV', 'Slow-scan TV pictures on FM and SSB: see [Pictures](#/help?s=pictures).'],
        ['FT8', 'On 144.174: see [FT8](#/help?s=ft8).'],
      ] },
      'Steady carriers (birdies, beacons) are found and locked out automatically and show as **Spur** on Channels. Noise, interference bursts and phantom signals from nearby strong transmitters are kept out of the recordings as far as possible.',
    ],
  },
  {
    id: 'channels', title: 'Channels',
    blocks: [
      'Every frequency the scanner watches: repeaters, simplex channels, and between them a **grid** of slots that catches anything else. The list is the scanner’s own, and people with permission write it here. Click a channel for its page: what is known about it, comments, and its recordings.',
      { ul: [
        'The chips filter the list: **Named**, **Repeaters**, **All**, **Grid**, **Priority**, **Locked out**, **Commented**. Search by name, notes, callsign, tone or MHz.',
        'The frequency links to its recordings; the name, or anywhere else on the row, opens its page. So does the channel name on Live and Recordings.',
        'Where several repeaters share an output frequency, it goes by the first; the others are listed under it with their tones. Live and Recordings name the one whose tone was heard, the first if there was no tone, and **Unrecognized repeater** if the tone is none of theirs.',
        '**Pair** links a repeater’s output to its input and back.',
        'Badges: **On air** right now, **Priority**, **Locked out**, **Spur** (locked out automatically), **Overridden** (locked out or prioritized with its button), **Live only** (played but not recorded), **Transcribed**, **No decoding**, **Not watched** (in the list, but in a range that is never recorded or outside what the receiver covers).',
      ] },
      { h: 'Say what you hear' },
      { dl: [
        ['Comments', 'Who or what you heard, on any frequency, listed or not. Everyone who sees Channels can read them; only people who are logged in see who wrote them.'],
        ['The pencil', 'Name a frequency nobody has identified, or correct a name, tone, callsign or notes. The new name shows on the recordings already made there too. This changes nothing about what is recorded.'],
        ['Changes', 'Everything done to that entry, by whom, each with an **Undo**.'],
      ] },
      'Each takes a permission: ask an admin if you don’t see the buttons.',
      { h: 'Change what is recorded' },
      { dl: [
        ['Add a channel, the pencil', 'With permission to change channels the form also has the frequency, repeater offset, mode, bandwidth, and what is done with a signal there. Changes work at once: the scanner keeps running, and calls on other channels aren’t interrupted.'],
        ['Never recorded', 'Ranges the scanner leaves alone, listed under the channels.'],
        ['Lock out', 'Stops the channel being decoded, played and recorded, for everyone. Its button asks once more first. To silence a channel only for yourself, use its Mute on the Live page instead.'],
        ['Priority', 'The channel always opens, even when the scanner is already recording as many channels as it allows at once.'],
        ['Record', 'Without it, the channel plays live but nothing is kept.'],
        ['Transcribe', 'Speech to text of every recording on the channel. It costs money, so switching it on also takes the permission to ask for transcripts.'],
        ['Decode', 'Its recordings are looked through for pictures and other data. On unless it is switched off.'],
        ['Wide audio', 'Recorded up to 6.8 kHz instead of 3.4, for data modes that fill the channel.'],
        ['Reset / Remove', 'Take back a lockout or priority set with its button. **Remove** clears a lockout on a frequency that isn’t a listed channel, such as an automatic spur lockout.'],
        ['Load or download the list', 'The list as a config file (TOML). Loading one shows what it would change first, and can add to the list, update it or replace it.'],
      ] },
    ],
  },
  {
    id: 'links', title: 'Links and sharing',
    blocks: [
      { ul: [
        'A page’s filters and the selected recording or packet are in its address. Copy it from the browser or use **Copy link** next to the filters.',
        'On Recordings, tick **Autoplay** next to Copy link and the link plays the selected recording when it is opened.',
        'Recordings and Data remember their filters in each browser tab: leave the page and come back, and it is as you left it. **Clear** starts fresh.',
        'Links from the Live page carry over what you clicked: a frequency opens its recordings, a waterfall click opens the minutes around it, a channel name opens it on Channels.',
      ] },
    ],
  },
  {
    id: 'account', title: 'Your account',
    blocks: [
      'Log in from the top right. If the scanner takes sign-ups, the same page has a form for them. Some scanners let you in at once; on others someone approves your request first, and until then logging in says it is waiting.',
      { dl: [
        ['Groups', 'What you can see and do comes from the groups you are in, on top of what every visitor has.'],
        ['Password', 'Change it on your account page. Other browsers logged in as you are logged out. If you have forgotten it, ask the operator to set a new one.'],
        ['API tokens', 'If you may make them, for scripts: everything the web pages do is in the API at `/api/v1`. A token can do what you can, or only what you tick. It is shown once, when it is made.'],
      ] },
    ],
  },
  {
    id: 'admin', title: 'Users, groups and Admin',
    blocks: [
      'The Admin tab shows the parts you have a permission for. With [several sites](#/help?s=sites), its pages are in two groups: **Overview** is about the site picked at the top, and the others are the same for all sites.',
      { h: 'Who may do what' },
      { ul: [
        'Each tab, and each thing a tab can do, has its own permission. Playing recordings is apart from seeing the list, and reading a transcript is apart from asking for one.',
        '**Visitors** is the group for anyone who isn’t signed in. Whatever it has, everyone has.',
        'A user has what their groups have. You can also tick permissions for one user alone.',
        '**admins** can do everything, always. The last active admin can’t be removed.',
        'Someone with **Manage users and groups** can only hand out permissions they have themselves, and can’t change an account that can do more than they can.',
        'Changes work at once. Open pages follow within half a minute.',
      ] },
      { h: 'Sign-ups' },
      'Sign-ups are closed until you open them. **Ask** puts each one on the Users page for you to approve; **Open** lets people straight in. Either way new accounts start in the groups you choose, and there are limits: 3 a day from one network, and a daily total you set.',
      'Cloudflare Turnstile can also check that whoever signs up is a person. It is on when the scanner is started with `TURNSTILE_SITE_KEY` and `TURNSTILE_SECRET_KEY` set.',
      { h: 'Access file' },
      'Groups, permissions, who is in what and the sign-up settings can be downloaded as a file and loaded on another scanner, or kept in version control. Loading one shows what would change first. People in the file who have no account on that scanner are skipped.',
      { h: 'The rest' },
      { dl: [
        ['Storage', 'Disk used by recordings against the budget. Near the budget, the oldest recordings are deleted (starred ones are kept).'],
        ['Data sent', 'Data served this month, and how much of the shared allowance is used. **No data limit** takes an account out of it.'],
        ['Activity', 'Logins, failed logins and changes, with who made them and from where. With several sites, it lists what was done at each of those that are connected.'],
      ] },
    ],
  },
  {
    id: 'trouble', title: 'If something looks wrong',
    blocks: [
      { dl: [
        ['No sound', 'Click **Resume audio** if it shows. Check the mode isn’t **Selected** with nothing pinned, the speaker isn’t muted, and the channel isn’t muted in this tab.'],
        ['“Connecting” at the top right', 'The page has lost its live connection to the scanner and keeps retrying. The scanner may be restarting.'],
        ['Dropped samples', 'The radio lost some data, usually from a busy computer or USB. Calls around then may have short gaps.'],
        ['A page looks out of date after an update', 'Reload the page.'],
      ] },
    ],
  },
];

function viewHelp(root, params) {
  root.append(helpHead('help'));
  const want = params.get('s');
  const toc = h('nav', { class: 'help-toc', 'aria-label': 'Help topics' },
    h('ul', {}, HELP.map((s) => h('li', {}, h('a', { href: `#/help?s=${s.id}`, 'aria-current': s.id === want ? 'true' : null }, s.title)))));
  const body = h('div', { class: 'help-body' }, HELP.map((s) =>
    h('section', { class: 'panel help-section', id: `help-${s.id}` },
      h('div', { class: 'panel-head' }, h('h2', {}, s.title)),
      h('div', { class: 'panel-body prose' }, s.blocks.map(helpBlock)))));
  root.append(h('div', { class: 'help-layout' }, toc, body));
  const target = want && document.getElementById(`help-${want}`);
  if (target) requestAnimationFrame(() => target.scrollIntoView({ block: 'start' }));
  else window.scrollTo(0, 0);
  return null;
}

/** The Help / What's new switch at the top of both pages. */
function helpHead(which) {
  return h('div', { class: 'page-title' },
    h('h1', {}, which === 'help' ? 'Help' : 'What’s new'),
    h('div', { class: 'chips' },
      h('a', { class: 'chip', href: '#/help', 'aria-pressed': String(which === 'help') }, 'Help'),
      h('a', { class: 'chip', href: '#/news', 'aria-pressed': String(which === 'news') }, 'What’s new')));
}

// ----- What's new -----
// The entries come from the scanner (/api/v1/news, from
// crates/web/news.toml), sorted by the release each came with. `help` points
// at the section that explains the feature; `admin` marks what visitors
// usually can't use.

// What's new read up to (the newest date seen) is kept per user: on the
// account for a logged-in browser, so it follows them to other browsers,
// and in this browser's storage for visitors.
const NEWS_KEY = 'scanner.newsSeen';
const accountNews = () => (state.session && typeof state.session.news_seen === 'string' ? state.session : null);
function newsSeen() {
  const acct = accountNews();
  if (acct) return acct.news_seen;
  try { return localStorage.getItem(NEWS_KEY) || ''; } catch (_) { return ''; }
}
/** The date of the newest entry, '' until the session is known. */
const newsLatest = () => (state.session && state.session.news_latest) || '';
/** Whether there are entries newer than the last visit to What's new. */
const newsUnseen = () => newsLatest() > newsSeen();
async function markNewsSeen(latest) {
  if (!latest) return;
  const acct = accountNews();
  if (acct) {
    if (acct.news_seen < latest) {
      acct.news_seen = latest;
      try { await api('/auth/news-seen', { method: 'PUT', body: { date: latest } }); } catch (_) { /* shown again next time */ }
    }
  } else {
    try { localStorage.setItem(NEWS_KEY, latest); } catch (_) { /* storage blocked */ }
  }
  renderHelpDot();
}
function renderHelpDot() {
  const a = $('#help-link');
  if (!a) return;
  const unseen = newsUnseen();
  a.classList.toggle('unseen', unseen);
  a.title = unseen ? 'Help · something new since your last visit' : 'Help and what’s new';
}

const newsDayFmt = new Intl.DateTimeFormat(undefined, { year: 'numeric', month: 'long', day: 'numeric' });
const PR_URL = 'https://github.com/python-aprs/sdr-scanner/pull/';

const RELEASE_URL = 'https://github.com/python-aprs/sdr-scanner/releases/tag/v';

function viewNews(root) {
  const seen = newsSeen();
  const running = h('p', { class: 'muted', hidden: true });
  const list = h('div', { class: 'news' }, h('div', { class: 'empty' }, 'Loading…'));
  root.append(helpHead('news'), running, list);
  window.scrollTo(0, 0);
  const day = (date) => {
    const [y, m, d] = date.split('-').map(Number);
    return newsDayFmt.format(new Date(y, m - 1, d));
  };
  const entry = (n) => h('li', {},
    h('div', { class: 'news-title' },
      h('strong', {}, n.title),
      seen && n.date > seen ? h('span', { class: 'badge live' }, 'New') : null,
      n.admin ? h('span', { class: 'badge', title: 'Needs a permission' }, 'By permission') : null),
    h('p', {}, n.text),
    h('div', { class: 'news-links muted' },
      h('span', {}, day(n.date)),
      n.help ? h('a', { href: `#/help?s=${n.help}` }, 'How to use it') : null,
      n.prs.map((p) => h('a', { href: PR_URL + p, target: '_blank', rel: 'noopener', title: 'The change on GitHub' }, `#${p}`))));
  const release = (r) => h('section', { class: 'panel' },
    h('div', { class: 'panel-head' },
      h('h2', {}, r.version
        ? h('a', { href: RELEASE_URL + r.version, target: '_blank', rel: 'noopener', title: 'This release on GitHub' }, r.version)
        : 'Not in a release yet'),
      r.released_s ? h('span', { class: 'muted' }, newsDayFmt.format(new Date(r.released_s * 1000))) : null),
    r.news.length
      ? h('ul', { class: 'news-list' }, r.news.map(entry))
      : h('p', { class: 'muted panel-body' }, 'Fixes and changes behind the scenes.'));
  // The pages are this scanner's, also when they show another site.
  api('/news', { hub: true }).then((r) => {
    running.textContent = `This scanner runs version ${r.version}.`;
    running.hidden = false;
    fill(list, r.releases.map(release));
    markNewsSeen(newsLatest());
  }).catch((ex) => fill(list, h('div', { class: 'empty' }, ex.message)));
  return null;
}
