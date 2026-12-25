# The .brarchive format, version 1

A `.brarchive` file is one BetterRecall backup: the whole history and the key that opens it, encrypted with the backup password. This page has everything needed to read one without BetterRecall. All numbers are little-endian unless said otherwise.

## What protects a backup

Only the password. Anyone who has the file and the password can read the whole history, and anyone without the password cannot, including the makers of BetterRecall. The file can be tried against guessed passwords without any limit, so its strength is the strength of the password.

The header is masked so that nothing in the file stands out in a hex editor. This is obscurity and nothing more: the mask comes from a constant in the public source code, and any program can take it off without the password. The header therefore holds nothing about the PC or the history.

## Layout

| Offset | Bytes | Content |
|---|---|---|
| 0 | 32 | Salt, random. Automatic backups made with the same saved password share it. |
| 32 | 128 | Header, masked |
| 160 | to the end | Payload |

### Header

Mask: `HKDF-SHA256(key = "betterrecall brarchive header", salt = the 32 salt bytes, info = "mask", length = 128)`, XORed over the 128 bytes. After removing it:

| Offset | Bytes | Content |
|---|---|---|
| 0 | 8 | `BRARCHIV` |
| 8 | 2 | Format version, 1 |
| 10 | 2 | Smallest format version a reader must know, 1 |
| 12 | 4 | Argon2id memory in KiB |
| 16 | 4 | Argon2id passes |
| 20 | 4 | Argon2id lanes |
| 24 | 8 | Payload length |
| 32 | 32 | SHA-256 of the whole payload (of the encrypted bytes) |
| 64 | 32 | Zero |
| 96 | 32 | SHA-256 of bytes 0 to 95 |

Later versions must keep the size, the mask, the marker, both version fields and the place of the checksum, so that an older BetterRecall can still say that a file is newer.

The SHA-256 of the payload finds accidents: a bad drive or a broken download. It is no protection against a person, who can calculate it again. That protection is the encryption below.

### Payload

| Offset in the payload | Bytes | Content |
|---|---|---|
| 0 | 32 | File value, random for every file |
| 32 | 256 + 16 | Chunk 0, the key block |
| 304 | n x (1 MiB + 16) | Chunks 1 and up, the body. The last one can be shorter. |

Each chunk is AES-256-GCM ciphertext followed by its 16-byte tag.

## Keys

1. Password: Unicode NFC, then UTF-8.
2. Master key: `Argon2id(password, salt, memory, passes, lanes)`, version 0x13, 32 bytes. BetterRecall writes 256 MiB, 4 passes, 1 lane. It refuses files that ask for more than 1 GiB, 10 passes or 4 lanes, or for more than half of the free memory.
3. `HKDF-SHA256(key = master key, salt = file value, info = "betterrecall brarchive v1", length = 39)`: the first 32 bytes are the AES key, the last 7 the start of every nonce.

Nonce of a chunk, 12 bytes: the 7 bytes from step 3, the chunk number as 4 bytes big-endian, then 1 for the last chunk of the file and 0 for all others. The file value is new for every file, so a key and nonce pair is never used twice, also when automatic backups share a master key. A chunk that is changed, moved, repeated, left out or taken from another file does not pass its check, and a file cut between two chunks has no last chunk.

Associated data: chunk 0 has the 32 salt bytes followed by header bytes 0 to 95 with the payload hash set to zero. All other chunks have none; they depend on chunk 0 through the key and the numbers.

## Key block (chunk 0, 256 bytes)

| Offset | Bytes | Content |
|---|---|---|
| 0 | 4 | Length of the index |
| 8 | 8 | Length of index and data together, without padding |
| 16 | 8 | Length of the body, with padding |
| 32 | 32 | Data key of the history |
| others | | Zero |

The data key is here as it is, not wrapped a second time. On the PC it is protected by the TPM, whose own key cannot be read out by anyone, so a backup has to hold the data key itself. A second wrap with the same password would add nothing: whoever has the password opens both.

## Body

The index, then the data of every entry in the order of the index without gaps, then zeros as padding. The length is rounded up (Padmé: at most 12 %, about 1 % for large files), so the file size says little.

The index is JSON in UTF-8, at most 16 MiB:

```json
{"appVersion":"0.8.0","createdMs":1766620800000,"automatic":false,"schema":2,"captures":1234,
 "oldestMs":1764028800000,"newestMs":1766620790000,"monthsLeftOut":[],
 "entries":[{"name":"store.db","packing":"none","stored":1048576,"size":1048576}]}
```

`packing` is `none` or `deflate` (raw deflate, only for small files). Databases and replays are encrypted with the data key already and do not get smaller, so they are stored as they are.

Entry names are a fixed list, not paths. A reader must refuse any other name and any name that comes twice.

| Name | Content |
|---|---|
| `store.db` | Main database: text, times, apps, vectors, chats, log of access |
| `keyframes/YYYY-MM.db` | Images of one month |
| `replays/<time>.mp4` or `.mp4.enc` | Saved replays |
| `settings.json` | Settings |
| `gate/rules.toml` | Recall Gate rules |
| `keys/recovery.bin` | Data key wrapped with the recovery code |
| `keys/unlock.bin` | Check value of the unlock password. BetterRecall never takes it over: a file from outside must not set a password that the user does not know. It only tells the user that one was there |

Not in a backup: models, caches, logs, the running replay, API keys, tokens and the key files that only this PC opens.

## Reading the history

- Databases: SQLite with SQLCipher 4 (`PRAGMA cipher='sqlcipher'`, `legacy=4`), raw key `HKDF-SHA256(key = data key, salt = empty, info = "betterrecall-sqlite", length = 32)`.
- A backup is a file from outside, so its databases are looked at before anything is written to them: with SQLite in defensive mode and `trusted_schema` off, every table, index and trigger is compared with the ones BetterRecall creates. Triggers, indexes and the full-text tables must have the same text. Other tables may have fewer columns, as an older version leaves them, but no other word. Anything else, a view for example, refuses the whole backup.
- Of the small values in the table `meta` only the ones that the database itself needs are kept. Settings signatures, rules, the backup folder and its key are dropped.
- `.enc` replays: the BetterRecall blob format with the key `HKDF-SHA256(data key, empty, "betterrecall-blob", 32)`: 20 bytes header (`BRB1`, 1, three zeros, 12 bytes nonce), then AES-256-GCM chunks of 64 KiB. The nonce has the chunk number XORed into its last 8 bytes (big-endian); associated data is the header and one byte that is 1 for the last chunk.

## What a reader says

| Check, in this order | Message |
|---|---|
| Marker or header checksum wrong | This is not a BetterRecall backup, or its first part is damaged. |
| Smallest version above 1 | This backup was made by a newer version of BetterRecall. Update first. |
| File length differs from the header | This backup is incomplete. |
| Argon2id settings too high | This backup asks for more than BetterRecall allows. |
| Chunk 0 does not open and the payload hash differs | This backup is damaged. |
| Chunk 0 does not open and the payload hash is right | The password is wrong. |
| A later chunk does not open | This backup is damaged. |
| A database has a part that BetterRecall does not create | This backup has database parts that BetterRecall does not make, so it is not restored. |

A header that someone changed and gave a new checksum is refused too, but with "The password is wrong": without the right key the two cannot be told apart.
