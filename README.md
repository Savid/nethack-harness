# nethack-harness

A NetHack observation and execution adapter for a caller, human or program, driving one game over a terminal
socket. It decodes the screen, remembers what was observed, routes over observed geometry and over squares the
caller told it about, runs bounded actions and reports what happened. It never decides what to do: it holds no
game reference tables, survival rules or advice, and it never answers a prompt the caller did not answer.

It is one static binary, `nethack-harness`, with no runtime dependencies. A client invocation sends one request
to a per-session daemon and prints its reply; the daemon owns the game's memory and the terminal connection.

```
caller ──exec──► nethack-harness <cmd>       client: one request, one reply, exit
                    │ <dir>/sock: one JSON request line, one JSON reply line
                    ▼
                 nethack-harness serve        daemon: one thread, blocked in accept, all state in RAM
                    │ one HTTP/1.1 keep-alive connection
                    ▼
                 terminal server: POST /terminal on a Unix socket
```

## Build

```sh
cargo build --release                                            # target/release/nethack-harness
cargo build --release --target x86_64-unknown-linux-musl         # the static release binary
```

The toolchain is pinned in `rust-toolchain.toml`. Tagged releases (`v*`) publish the musl binary and its
`.sha256`.

## The game it reads

The terminal is an 80×24 TTY running NetHack with its standard keyboard bindings and letter movement, colour, the
turn counter (`time`) and pet highlighting (`hilite_pet`), and the default ASCII symbol set. A map drawn with
DECgraphics, IBMgraphics or another non-ASCII symset is refused with that explanation. `!autopickup` is
recommended, so walking does not pick things up.

## Command line

```
nethack-harness [--dir D] [--json] [--socket PATH] COMMAND
```

| Option | Meaning |
| --- | --- |
| `--dir D` | Session directory holding `sock`, `sock.lock`, `lock` and `log` (default `.nethack-harness`). It is created readable by its owner only, and the socket is mode 0600. |
| `--json` | Print the reply object instead of its text. |
| `--socket PATH` | Terminal socket a newly started daemon connects to (default `/run/nethack/terminal.sock`). |

| Command | Effect |
| --- | --- |
| `look` | Print the view. Reads the inventory with `i` unless the one held is from this turn, names monsters by farlook and reads underfoot with `:` when needed; uses no game time. |
| `send [--guard TEXT]… [--at TEXT]… KEYS` | Type 1 to 256 bytes, then print the view with the prompts they passed. Keys stop before a prompt whose text contains a `--guard` text, and go only where an `--at` text says they belong. |
| `go [--wet\|--lava\|--inland] [--near N] [--avoid X,Y]… TARGET` | Walk the shortest known route to `TARGET`, at most 64 steps, then print the view. `--wet` lets the route step into remembered water; `--lava` into remembered water and lava; `--inland` keeps it off every square beside remembered water. `--avoid X,Y` keeps the route out of a square. |
| `steps [--near N] KEYS` | Walk the caller's own steps, 1 to 64 direction keys (`hjklyubn`), then print the view. It stops as a `go` walk does; no square of the way need have been seen, and none is routed around. Its steps go without `go`'s `m` prefix, so the game says what lies on each square, but onto a monster drawn there. |
| `rest [--near N] COUNT` | Search in place up to COUNT times (1 to 200), then print the view. |
| `explore [--near N] LEGS` | Walk up to LEGS legs (1 to 30) of `go frontier`, then print the view. |
| `fight DIR COUNT HP` | Attack toward `DIR` (one of `hjklyubn`) with `F` up to COUNT times (1 to 20), stopping once HP is at or below `HP` (0 to 9999), then print the view. |
| `learn ROW… COLOURS…` | Tell the harness about squares of the current level it has not observed: the map's 21 rows, then their 21 rows of colours. Sends nothing to the game and prints `learned N squares`. |
| `request JSON` | Send one request object, as the socket API and `schema` describe it. |
| `stop` | Stop the session's daemon. With none running it prints `no daemon is running` and exits 0. |
| `schema` | Print every command's request as JSON Schema, with its bounds and exit codes. Starts no daemon. |
| `serve` | Run the daemon in the foreground (the client starts it on demand). |

Options come before the command, so `send` keys may start with `-` (`send -` sends a minus). `send` escapes are
`\e` Escape, `\r` Enter, `\n`, `\t`, `\\` and `\xHH`, which sends exactly that byte (`\xf0` is M-p); other
characters must be ASCII. Keys are written one at a time, so a prompt opened by one is seen before the next
arrives; text typed into a free-text prompt goes as one batch up to the key that ends it. A `--More--` a key
raises is paged through before the next key is sent, so keys always reach the prompt or the command line behind
it: the game drops every key but space, return and escape at a page, and an escape there also hides the rest of
that action's messages. A space of the caller's own still dismisses a page. `--More--` pages left open after the
last key are dismissed too, and the text of every page, including text windows such as "Things that are here",
is reported. An escape that ends text typed into a free-text prompt sends the second escape the game needs,
since the first only clears what was typed.

`go` takes `x,y`, `<`, `>`, a map glyph, a kind listed under `seen:` (`door`, `open door`, `altar`,
`fountain`, `sink`, `dart trap`, …) or `frontier`, and walks to the nearest match by known route. For a closed door
it walks to a square beside it. `frontier` walks to the nearest group of frontier squares, and at the end of a known
corridor follows the corridor on. In a group, it walks to the farthest square that no walked square touches. When
the hero has walked beside every square of the group, such as the next strip of a dark room, it walks to the square
that shows the most unknown squares around it, the nearest of those first. A frontier square that only a step the
game refused reaches, such as a squeeze between two obstacles it does not let a laden hero through, is no frontier
target until the hero leaves the level. A square that showed only a monster, sensed beyond sight by telepathy,
detection or infravision, and shows none now, never showed its ground: when no other frontier is left, a square
beside one is a frontier square. Routes never cross remembered water except with `--wet` or `--lava`, nor
lava except with `--lava` (below), cross a remembered trap or a step the game refused only where no other route
exists, and pass through the highlighted pet. When no route exists `go` sends nothing and says why, such as
`no known route to >: it is behind the closed door at 33,5` (as `seen:` names it). With no frontier to reach,
`go frontier` names the nearest unexplored squares beside remembered ground, up to four, marking one that showed
only a monster: `no reachable known square borders unexplored ones; unexplored beside remembered ground, none
reachable: 23,17 (only a monster showed there), 31,11`. A walk or rest
stops short when a monster arrives (a
monster with no monster of the same glyph and colour within one square of it at the previous step; `I` and warning
digits never count), a message appears, the status, conditions or terrain change, HP becomes full, the hero is engulfed, a step is
refused or a prompt opens. A rest also stops when three searches in a row leave the screen unchanged (`nothing
changed`), and checks its last search too; searches that pass no game time and change nothing but the message
were refused by the game (`no time passed`, exit code 1). A `frontier` walk that follows a corridor stops where
the corridor branches or ends.

A rest reads the turn counter before and after each search. A search after which it reads the same took no time,
and the report counts those searches and says what the screen showed with them: the message the game wrote (`the
game said "…"`), the prompt that opened (`prompt "…"`), `screen unchanged` when nothing on screen changed, or
`turn counter unchanged, no message or prompt` when only other parts of the screen changed. It reports what the
screen showed, not why: a game that refuses a search with a message may show nothing at all for the same search
again, and a hero that acts twice in a turn leaves the counter where it was. A rest that did not see the turn
counter at its start or end says `turn counter not shown` and counts nothing.

`go --wet TARGET` is for a caller whose hero can cross water (flying, levitating, swimming): its route may also
step into remembered water (a blue `}`), never lava or a `}` of another colour, and of routes equally short it takes
the one with fewest steps into water. Each step into water is sent after the `m` prefix, which the game takes as a
deliberate move into known water without its swim check (`paranoid_confirmation:swim`). The harness does not judge
whether the hero can cross; what the game does is reported. A step into water that leaves the hero where it was,
such as `You avoid stepping into the water.`, stops the walk short (exit code 2) with the game's message under
`msg:` and `wet step X,Y->X,Y refused`; it is not tried again or routed around. The report counts the steps sent
into water. Without `--wet`, nothing changes.

`go --lava TARGET` is for a caller whose hero floats or flies for the whole crossing: its route may also step into
remembered lava (a red `}`), and is otherwise a wet route. Each step into lava is sent after the `m` prefix too, a
refused one stops the walk as a refused wet step does, and the report counts steps into lava with those into water.
The harness does not judge whether the hero can cross.

Other route steps go after the `m` prefix too, except onto a square where the game checks first, which gets the plain
key: remembered water, lava or a trap, a coloured `#` such as a gas cloud, or a gray `#` beside floor the screen
showed. A gray cloud draws as a corridor does, and a corridor square is never beside a room's floor but through a
doorway, so that `#` may be a cloud over lava the screen never showed uncovered. A cloud drawn over remembered floor,
liquid or a trap leaves that terrain remembered.

Open air draws as a cyan blank, in sight on the Plane of Air and inside the Plane of Water's bubbles: it is ground
routes cross, and no frontier. The Plane of Air keeps no memory of what the hero saw, so every square out of sight
draws as a gray `#` cloud: there each `#` is remembered as drawn, even over air, every one is passable, and a route
crosses as few as it can before it is shortest, as it does traps, since lightning strikes from clouds. Without
levitation or flying the game spends most moves there on turbulence and leaves the hero in place (`You tumble in
place.`, `You can't control your movements very well.`, `It's hard to walk in thin air.`): a walk tries the step
again, a turn each, up to 20 times, while that is all the game said, and its step count counts squares moved.

`go --avoid X,Y TARGET`, repeated for up to 1680 squares (every square of the map), routes around those squares as it routes around
monsters. The harness reads the map, not the game's rules, so it cannot know that a square is a trap door, inside
a monster's reach, or part of a crowd the caller will not walk into: the caller names them. The target itself is
never avoided, so naming the square the walk ends on changes nothing. Of the squares a target matches, such as
the frontier groups or every door, the walk goes to the nearest one a route around them reaches, so a nearer
match that only a told square leads to is passed over. When no route reaches the target without
entering one of them the walk is refused with `no route to TARGET that keeps out of the N squares told of`, and
nothing is sent — a caller that meant to keep the hero out of somewhere hears that it could not, rather than
being walked through it.

`go --inland TARGET` takes a route that enters no square beside remembered water (any of its eight neighbours a
blue `}`); the hero's own square may be one. When only a route beside water reaches the target, `go` sends nothing
and says `every known route to TARGET passes beside water`.

`--near N` on `go`, `steps` or `rest` (1 to 80; options may come before or after the operand) narrows the monster stop to a
radius the caller picks: a monster stops the walk or rest only when it is within N squares of the hero (the larger
of the column and row distances), measured from where the hero is at each step. A monster counts when it comes
into view inside the radius, or moves into it from outside; one already inside that moves a square does not. The
stop reads `a monster came within N squares of the hero (d 41,8, 2 away)`. Every other stop is unchanged, and
without `--near` a monster coming into view anywhere stops the action, as above.

`learn` tells the harness about squares of the current level that it has not observed, so that a route can cross
them and `go` can reach a target the hero never saw. Its 42 operands are the map as the view draws it: 21 rows of
80 characters, row 1 first, each character the square's map symbol and a space where nothing is told; then 21 rows
of 80 colours, each character the game's colour number for the square above it as one hex digit:

| Digit | Colour | Digit | Colour | Digit | Colour | Digit | Colour |
| --- | --- | --- | --- | --- | --- | --- | --- |
| `0` | black | `4` | blue | `8` | no colour | `c` | bright blue |
| `1` | red | `5` | magenta | `9` | orange | `d` | bright magenta |
| `2` | green | `6` | cyan | `a` | bright green | `e` | bright cyan |
| `3` | brown | `7` | gray | `b` | yellow | `f` | white |

The digit under a space is not read. A told square is remembered as if the screen had drawn that symbol in that
colour, and the harness alone decides what it is and whether a route may enter it, exactly as for a square it
observed. Only a square with no terrain remembered on it is learned: one the screen has shown terrain on, or one
told before, stays as it is, and a monster letter, an `I` or a warning digit tells nothing about its square. A square
the screen has shown only an object on is learned too, its terrain under the object, unless the told symbol is
itself an object. The reply counts the squares learned.

Told squares differ from observed ones in these ways only:

- They are not drawn on the map and do not count as explored: the map, `frontier:` and `go frontier` are the same
  with and without them, and a `frontier` walk follows no told corridor.
- A feature remembered only from a told square is listed under `seen:` with `(told)`, and is left out of
  `stairs_up` and `stairs_down`. A told object only makes its square one a route may enter; it is not listed.
- Once the screen shows a told square, or the hero stands on it, what was told is forgotten and what is observed
  takes its place, unless the screen shows an object there: the object covers what was told, which stands.
- A `go` walk counts the steps that entered told squares. A told square the screen shows as it was told is no
  change of terrain to the walk; one it shows otherwise is judged like any other change. A step the game refuses
  onto a told square is remembered like any refused step.

`send --guard TEXT` (up to 16, each 1 to 80 printable ASCII characters, before the keys; the keys are always the
last operand, so `send --guard` sends those seven keys) leaves alone any question whose text contains one of the
texts: the key that would answer it and every key after are not sent, the question stays open under `prompt:`,
and the report says `stopped: the guarded prompt "…" opened; N keys were not sent` (exit code 2). The caller
answers it, or not, with another `send`.

`send --at TEXT` (the same bounds, and the mirror of `--guard`) says where the keys belong: the text of the
prompt they answer, or what the game waits for by name (`play` for the map, and `more`, `menu`, `item`,
`direction`, `choice`, `text`, `position` or `spell`). Where the game waits at none of them, no key is sent at
all and the report says `stopped: the game waits at "…", not at "…"; N keys were not sent`. Keys written for a
prompt do something else where that prompt never opened: `z` and a wand's letter and a direction walked a hero
two squares once the wand was gone, and a `>` meant as a direction is the stairs. `send --at "For what do you
wish" "7 blessed wax candles\r"` types the wish or nothing.

`explore N` walks `go frontier` leg after leg, each to the nearest frontier by known route, at most N legs. A leg
that ends the way a walk ends on its own (done, `new terrain came into view`, `the corridor ends`, `the corridor
branches`, `it reached its step limit`) is followed by the next; any other stop ends the exploration with that
leg's reason, as do `down stairs came into view` on a level that showed none before, `a leg took no step`, and
`no frontier is left: …`. With no frontier at the start it sends nothing and says why, as `go frontier` does
(exit code 1). The report line counts the legs: `explore 8: 3 legs, 20 steps, 19 turns, now at 44,17; stopped:
…`; it is `done` when the last leg walked ended on its own. `--near N` applies to every leg.

`fight DIR COUNT HP` attacks toward `DIR` with `F` and the direction key, one attack at a time, while the monster
(or `I` or warning digit) shown on that square at the start is still shown there, looking the same; the highlighted
pet stepping in where another monster stood stops it with `the highlighted pet is shown at X,Y`. It stops
once the status line shows HP at or below `HP`, a prompt opens (such as the game asking whether to attack a
peaceful monster), a condition changes, or the hero is engulfed or released, and is `done` after COUNT attacks.
While the hero is engulfed it attacks whatever the direction, until released. With HP already at or below `HP`, or
with no monster shown on the square, it attacks nothing and says why (exit code 1); `send F` and the direction
attacks the square anyway. The report counts attacks: `fight l 6 4: 2 attacks, 2 turns, now at 22,4; stopped: no
monster is shown at 23,4`, with the game's messages under `msg:`.

`look` reads the inventory while the map waits for a command, unless memory holds one read on this turn: `i`,
`>` for each further page of the menu, then Escape. It takes no game time, and its lines are the view's
`inventory:` line and `facts.inventory`.

After `send`, `go`, `steps`, `rest`, `explore` and `fight`, as with `look`, the daemon names new or moved monsters by farlook (`;`, at most
eight per command; a name that follows its monster's move needs none) and reads underfoot with `:` where the hero stands on a square never seen, an object square, or
a known engraving last read on an earlier turn, or a square the game has just reported an object reaching or leaving
(an inventory line for something picked up, `You drop`, `You put`, or nothing there to pick up). Both take no game time and run only while the map waits for a
command.

When the game ends during a command, the daemon pages through the end-of-game screens, answering `n` to the
disclosure questions and dismissing `--More--`, past the tombstone and the farewell to the score list the game
prints as it exits. It reports what they say under `end:` and in `facts.end`. Afterwards every command answers with
exit code 3 and sends nothing; the terminal closing once the game has exited is not an error.

The client connects to `<dir>/sock`. When nothing answers it takes `flock(<dir>/lock)`, checks again, starts
`serve` in its own process group with standard error to `<dir>/log`, and waits up to 10 s for it to listen. The
daemon holds `flock(<dir>/sock.lock)` while it serves, so a refused connect to a live daemon (its queue of waiting
clients is full) is retried for up to 10 s rather than starting a second one.

A command stops sending to the game after 60 s and stops short (exit code 2), so a slow or stuck game cannot hold
the caller; the client waits at most 90 s for its reply.

The client writes the reply unbuffered and waits up to 30 s for a standard output that would block, such as a full
non-blocking pipe. A failure of the client's own (no daemon reachable, no reply, a reply it cannot read) is said on
standard error and, with `--json`, as a reply object with code 1 on standard output; when the daemon closed the
connection without a reply, that text quotes the end of `<dir>/log`. A panic while the daemon plays a command is
answered as code 1 with the panic's message and place, also written to the log, and the daemon serves on; a panic
in the client is said the same way.

### Exit codes

| Code | Meaning |
| --- | --- |
| 0 | Done. |
| 1 | Refused or failed, with the message: no route, a prompt is open, a search that passed no time, no monster to fight. |
| 2 | Stopped short; the report line says why. |
| 3 | The game is over; `end:` and `facts.end` hold the end text. |
| 4 | The terminal is closed or cannot be reached. This is not a death. The daemon exits after telling a client. |
| 5 | Held: the game takes no input yet; the keys from the refused one on were not sent. |
| 6 | The client could not print the reply, or the daemon's code was out of range; standard error and `<dir>/log` say which. |
| 64 | Usage: bad arguments or a malformed request. |

## Socket API

A program may talk to the daemon directly. Connect to `<dir>/sock`, write one JSON request line (at most 32768
bytes, all of it within 2 s), read one JSON reply line. One request per connection; requests are served one at a
time, in order.

```json
{"cmd": "look"}
{"cmd": "send", "keys": "Fh"}
{"cmd": "go", "target": "frontier"}
{"cmd": "go", "target": ">", "ground": "wet"}
{"cmd": "steps", "keys": "lllnj", "near": 3}
{"cmd": "rest", "count": 20}
{"cmd": "rest", "count": 20, "near": 3}
{"cmd": "send", "keys": "#pray\\ry", "guard": ["Are you sure you want to pray"]}
{"cmd": "explore", "count": 8}
{"cmd": "fight", "direction": "l", "count": 6, "hp": 4}
{"cmd": "learn", "rows": ["…80 characters…", …21 rows], "colours": ["…80 hex digits…", …21 rows]}
{"cmd": "stop"}
```

`repeat` types its keys (1 to 8) that many times (1 to 480) ahead of `keys`, as if written out before them; they do
not count toward the 256 of `keys`. Where the game waits for a command, up to one repetition goes in one write, and
an Escape only ever starts a write, so it meets a screen the harness read: a `--More--` before it is paged as it is
for keys sent one by one. So every key of a write but its last must draw nothing, as `m` or a count digit does: a key
that takes game time comes last in the repetition or just before an Escape. Twenty forced searches, then a sit:

```json
{"cmd": "send", "repeat": {"keys": "ms\\e", "times": 20}, "keys": "#sit\\r"}
```

`keys` uses the escape syntax above. Each command takes exactly its own fields: `send` requires `keys` and takes an
optional `repeat`, `guard` and `at`, `go` requires `target` (at most 64 bytes) and takes an optional `ground` (`"dry"`, `"wet"` as
`go --wet`, `"lava"` as `go --lava` or `"inland"` as `go --inland`) and `avoid` (up to 1680 squares as `x,y`, every square of the map), `steps` requires `keys` (1 to 64 direction keys), `rest` requires `count` (1 to 200), `explore` requires `count` (legs, 1
to 30), `go`, `steps`, `rest` and `explore` take an optional `near` (1 to 80, as `--near`), every command but `learn` and
`stop` takes an optional `names` (`false` names no monster by farlook after it, for a caller that knows them by the
server's own list; only a monster's glyph where that list has none is still looked at, as a statue or a blank square
of stone is), `fight` requires `direction`,
`count` (attacks, 1 to 20) and `hp` (0 to 9999), `learn` requires `rows` and `colours`, and any other field is
refused with code 64. `nethack-harness schema` prints each command's fields as JSON Schema, and `nethack-harness
request JSON` sends such an object through the client. `rows` and `colours` are each 21 strings of 80 printable ASCII
characters, as the `learn` operands above: `rows[0]` is map row 1 and a string's first character is column 0. A
request with another number of rows, a row of another length, or a character other than `0` to `9` or `a` to `f`
under a square of `rows` that is not a space is refused with code 64. The reply is

```json
{"code": 0, "text": "…the text view…", "facts": {…}}
```

`learn` answers code 0 with the text `learned 12 squares` (`learned 1 square`) and no view: its `facts` hold only
empty lists. Before the first map it answers code 1 with `learn: no level has been seen yet`.

A connection that closes without sending anything gets no reply. Only the client starts a daemon on demand; a
program using the socket directly starts one with `nethack-harness --dir D --socket PATH serve`, which prints
`ready` once it listens.

## The text view

A `look` at the start of a recorded game:

```
Dlvl:1 $:0 HP:14(14) Pw:5(5) AC:4 Xp:1 T:1
Hero the Candidate St:17 Dx:13 Co:13 In:10 Wi:14 Ch:8 Neutral
monsters: d tame little dog 32,5 adjacent k; d jackal 36,6 4 away
   30        40
   01234567890
 3 -----------
 4 |../.......
 5 +.d.......|
 6 |.@...d...|
 7 --+--------
you: 32,6  here: < up stairs; There is a staircase up out of the dungeon here.
seen: + door 32,7 (adjacent j), 30,5 (1)
items: / 33,4 (2)
frontier: 40,4 (8)
```

Other commands add a report line at the top and, when they apply, lines such as:

```
rest 20: 3 searches, 3 turns; stopped: a monster came into view or next to the hero (d 41,8)
rest 20: 20 searches, 15 turns, 5 took no time (turn counter unchanged, no message or prompt); done
rest 5: 4 searches, 0 turns, 4 took no time (1 turn counter unchanged, no message or prompt; 3 screen unchanged); stopped: no time passed; beside the hero: Jay's ghost (shown blank) 51,18
go --wet <: 4 steps, 1 wet, 4 turns, now at 16,3; done
go >: 9 steps, 4 told, 9 turns, now at 60,12; done
inventory: (T:4) a - a +0 scalpel (weapon in hand); b - an uncursed stethoscope
answered: "Do you want your possessions identified? [ynq] (n)" ← n
end: killed by a jackal
```

The parts, in order:

- **Report line**, after `send`, `go` and `rest`: the command with its options (`go --wet --near 3 >`, `go --inland >`), steps or
  searches, for `go --wet` the steps into water (`N wet`), for `go` the steps that entered told squares (`N told`,
  when there were any), turns passed, for `rest` the searches that took no time (`N took no time (…)`, each
  distinct answer on screen after its count unless one covers them all, at most eight listed and any others as
  `N more`), where the hero is, and `done` or `stopped:` with each reason. A rest whose searches took no time and a
  walk whose hero did not arrive where expected add `; beside the hero:` and each monster beside the hero, as
  `monsters:` lists it without its distance; a monster stop names a monster drawn blank as `blank`.
- **Status**: the game's two status lines, spaces squashed.
- **`msg:`**: each complete message written during the command, joined across wrapped rows. Text already on a
  screen printed in full is not repeated. A command reports its last 32 lines, after `(N earlier lines left out)`.
- **Prompts**: `prompt:` with the question, `cursor:` while targeting, and `keys:` with the answers the screen
  offers. Menus, `--More--` windows and the end of the game print `screen (MODE):` and the screen rows instead of
  the map.
- **`monsters:`**, above the map: glyph, farlook name, `pet` when highlighted, square, and distance or `adjacent K`
  (the move key toward it). The farlook name is the farlook's last parenthesised group, whole, with the game's own
  words for the monster's state kept (`green slime, can't move (paralyzed or sleeping or busy)`, `peaceful
  cockatrice`). A name lasts while the monster stays on its square looking the same, and follows it
  to a new square only when that move is the one its look could have made: exactly one monster of that glyph,
  colour and pet highlight left within 2 squares, exactly one arrived on a square the last screen did not show it
  on, and it stands more than 2 squares from the hero; any other move is looked at again, and so is a carried name
  once its monster is within 2 squares. Where the terminal's server lists the level's monsters, each with an id, a name also
  follows the monster it was read from to any square not beside the hero, as good as looked at now: while the server
  says nothing else new of it, the screen draws it the same, the name tells no state of it (`, asleep`) and the hero
  is not hallucinating. `(looked T:n)` marks a name from an earlier turn. A square the screen shows blank where this level remembers terrain or an
  object the screen showed is a monster drawn blank, such as a ghost: it is listed as its farlook name and
  `(shown blank)` in place of its glyph (`monsters: Jay's ghost (shown blank) 50,18 adjacent l`), is named by
  farlook, blocks routes and stops walks and rests as any monster does. None is listed while the hero is blind,
  when more than 8 such squares show, as after the map was forgotten, nor where the square's farlook answered
  terrain, such as `can be many things (stone)`.
- **`stale names:`**, after `monsters:` and only when it happened: a carried name, or one a move would have
  carried, that the fresh look of a monster within 2 squares of the hero named otherwise, as `d 34,6 jackal (looked T:1), a look now
  says coyote`.
- **Map**: without blank rows, cropped to known columns, with column numbers above and row numbers on the left.
  Every position is `x,y`: x the terminal column, y the terminal row (the map is rows 1 to 21).
- **`you:`**: the hero's square and what is underfoot: remembered terrain, `engraving` for an engraved square,
  and what the game said about the square.
- **`sea monsters:`**: the last six squares where a sea monster (`;`) was shown on this level, newest first, while
  the hero was neither blind nor hallucinating: the farlook name of the square when it was looked at showing the
  same glyph and colour or `(not looked at)`, such as for one seen only during a walk, square and `T:n`, the turn
  it was seen there: `sea monsters: giant eel 41,9 T:812; (not looked at) 16,7 T:790`.
- **`seen:`**: remembered stairs, traps, altars, fountains, sinks, water, lava, doors, and squares that may be a door
  or an object, grouped by kind (glyph and name). Kinds with fewest squares come first, so a kind seen on one square
  is never hidden by one seen on hundreds; kinds with as many squares go by their nearest square. Each kind lists
  its nearest three squares by route with the route length, `(no route)` or `(blocked)`, then `+N more` of that
  kind: `seen: > down stairs 60,12 (no route); + door 32,7 (adjacent j), 30,5 (1); } water 33,6 (adjacent l),
  34,6 (no route), 35,6 (no route), +712 more`. A square the harness knows only because the caller told it is
  marked `(told)` after its route: `seen: > down stairs 60,12 (9) (told)`. Stairs, an altar, a fountain or a
  throne with no route that lie in an area of known terrain edged by a closed door say `(behind closed door X,Y)`
  instead of `(no route)`, naming that area's closed door nearest the hero. **`items:`**: remembered objects.
  **`frontier:`**: known ground beside unexplored squares. These two list the nearest six by route with the route
  length, `(no route)` or `(blocked)`, then `+N more`.
- **`inventory:`**: the last inventory menu the game showed, whoever opened it, with the turn it was shown.
- **`answered:`**: each prompt the sent keys passed and the key that answered it, marked
  `(typed into a text prompt)` when the keys went into a free-text prompt; the last 32, after
  `(N earlier prompts left out)`.
- **`end:`**: the death line, then every end-of-game message line. The death line is the game's own words for the
  death, whole: the tombstone's text, continued from the game's entry in the score list, which prints the reason in
  full where the tombstone leaves out the circumstances and cuts off what its lines cannot hold (the score list's
  `Killed by a gray unicorn, while praying.` completes the carved `killed by a gray unicorn`). Without a tombstone
  it is the final summary line.

An engraving on room floor (a bright blue `` ` ``) is passable floor; any other `` ` `` is a boulder. A bright
white `0` is warning level 0, a monster sensed but not seen; any other `0` is a boulder. A white `|` is a grave,
which routes cross; a gray one is a wall. Traps are remembered from the map's `^` and from the game's description
of the hero's square (`There is a dart trap here.`), which also names the trap. A trap going off (`A dart shoots
out at you!`, `Kaablamm!`) is only a message: the game draws a trap the hero set off once the hero steps off it,
and the same words report traps that monsters set off. A remembered trap whose square the screen shows with other
terrain is forgotten, with its name and the notes underfoot that describe it.

## Facts

`facts` is the machine form of the view. Optional fields are left out when unknown.

| Field | Type | Meaning |
| --- | --- | --- |
| `dlvl`, `turn`, `hp`, `hpmax`, `xl`, `ac` | int? | From the status lines. |
| `hunger` | string? | The hunger word on the status line. |
| `pos` | `[x, y]`? | The hero's square. |
| `here` | string? | What is underfoot, as `here:` prints it. |
| `prompt` | string? | The open prompt's text. |
| `msgs` | string[] | Messages written since the last reply. |
| `monsters` | object[] | `{name?, glyph, x, y, dist, looked_turn?, pet?}`, nearest first; `glyph` is `" "` for a monster drawn blank. |
| `items`, `seen` | object[] | `{glyph, label, x, y, steps?, blocked?, behind?, told?}`, every one, nearest by route first; `behind` is the `[x, y]` of the closed door a place with no route lies behind, as `seen:` names it; `told` is `true` in `seen` for a square known only because the caller told it. |
| `frontier` | object[] | `{x, y, steps}`. |
| `stairs_up`, `stairs_down` | `[x, y]`? | Observed stairs on this level; told ones are only in `seen`. |
| `inventory` | object? | `{turn?, lines[]}`, lines such as `a - a +0 scalpel (weapon in hand)`. |
| `report` | object? | `{verb, done, stopped[], steps, legs?, wet?, told?, turns?, no_time?, no_time_why?, error?}` for `send`, `go`, `steps`, `rest`, `explore` and `fight`; `steps` counts keys, steps, searches or attacks, and `legs` the legs `explore` walked; `wet` counts the steps `go --wet` sent into water, and `told`, present for every `go` that walked, the steps that entered squares that were told when the walk began. For a `rest` that saw the turn counter at its start and end, `no_time` counts the searches after which it read as before, and `no_time_why` lists what the screen showed with them, one `{searches, why, text?}` per distinct answer in the order first seen, at most eight: `why` is `message` or `prompt` with its `text`, `screen unchanged`, or `turn counter unchanged`. |
| `answered` | object[] | `{prompt, key, text_entry?}`; `key` in escape syntax. |
| `end` | object? | `{death?, lines[]}` once the game is over; `death` is the death line, verbatim. |

## Terminal protocol

The daemon talks to a terminal server over one persistent HTTP/1.1 keep-alive connection on a Unix socket. It
needs exactly this protocol:

```
POST /terminal
{"input": "<base64 bytes>", "after": <cursor>, "wait": <ms 0-3000>}

200 {"output": "<base64 bytes>", "cursor": <n>, "truncated": <bool>, "waiting": <bool>}
```

- Every field of the reply is required, `output` is a string, and base64 is padded with `=`. A reply missing a
  field, with a null `output`, or with unpadded base64 fails the command (exit code 1).
- `output` is the terminal output after `after`, empty when there is none, and `cursor` the position after it. `truncated` says output
  between `after` and the oldest kept byte was dropped. A cursor that goes backwards means the server restarted;
  the daemon reads from 0 again.
- `waiting` is true when the game is blocked reading a key, has consumed all input sent so far, and all its output
  is in `output`.
- With `wait` > 0 the server holds the reply until `waiting` is true or the deadline passes, whether or not input
  was written; with `wait` 0 it answers at once. A frozen, stopping or ended game answers at once with
  `waiting: false`.
- `503` means busy; the daemon retries with pauses growing from 10 ms to 1 s, for at most 5 s.
- `410` with a body containing `waiting` (such as `waiting to start`) means the game takes no input yet: exit code 5.
- Any other `410` means the terminal is closed: exit code 4.

A server may also list the monsters on the hero's level, as of the last reply that said `waiting`:

```
GET /monsters

200 {"mons": [{"id": 62, "x": 40, "y": 6, …}]}
```

- `id` stays a monster's own for as long as it lives, and `x` and `y` are the game's square, one column right of the
  screen's and one row above it. Every other member is kept as given: a name read by farlook follows its monster
  until one of them changes.
- A server that lists none answers `404` and is not asked again.

The daemon sends each key batch with `wait: 3000` and treats `waiting: true` as settled. While `waiting` stays
false it reads again with `wait`, at most 4 times (about 12 s more); a game still busy after that stops the command
short (exit code 2) and the keys after the batch are not sent. Screen shape (the cursor on `@` with the status
drawn, `--More--`, a menu footer, the cursor on row 0) only classifies what the game is waiting for, never when it
is done.

Before its first command, and again whenever the output restarts, the daemon reads with `wait: 3000`, so a game
still starting up has drawn its first screen. If no full clear of the screen has been seen, it asks the game to
redraw (`^R`). It then dismisses the `--More--` pages the screen opens with, such as the welcome, and reports
their text with the next view. No caller key is spent on any of this.

A reply must arrive in full within its `wait` plus 5 s. A connection that fails partway through a reply fails the
command (exit code 1) and is replaced for the next one. Input is never sent twice: a kept connection is checked
before input goes out on it, and one that closes after taking input without answering is reported as an unknown
outcome (exit code 1).

## Resources

The daemon has no timers and no polling: idle, it is blocked in `accept` and wakes for nothing. Its memory (the
terminal grid, level maps, notes, inventory, names) lives in fixed-size structures reused across commands. It
writes only its log, on errors. The client is one short-lived process that connects, writes, reads and exits.

## Development

```sh
cargo fmt --all --check
cargo clippy --all-targets -- -D warnings
cargo test
GOLDENS_WRITE=1 cargo test --test goldens   # rewrite tests/goldens from the current view; review the diff
cargo test --release --test bench -- --ignored --nocapture --test-threads 1   # resource measurements and bounds
```

The tests include per-module unit tests, golden views of recorded screens in `tests/fixtures/screens`, and end
to end runs of the real binary as client and daemon against a fake terminal server that implements `wait` and
`waiting`.
