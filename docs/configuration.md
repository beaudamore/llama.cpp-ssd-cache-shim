# Configuration

The shim reads a `.env` file (`KEY=VALUE`, `#` comments, optional quotes) from next to the script, or from `--env PATH`.
A real environment variable with the same name overrides the file, which is how a service manager or a container can
inject secrets. Run one shim per llama-server, each with its own file.

## Network

| Key | Default | Meaning |
| --- | --- | --- |
| `LISTEN_HOST` | `0.0.0.0` | Interface the shim listens on. Use `127.0.0.1` if only local clients connect. |
| `LISTEN_PORT` | `8090` | Port clients connect to. Point them at `http://host:PORT/v1`. |
| `UPSTREAM_HOST` | `127.0.0.1` | llama-server host. |
| `UPSTREAM_PORT` | `8080` | llama-server port. |
| `UPSTREAM_API_KEY` | empty | Bearer key for the shim's own calls to llama-server (`/props`, `/slots`). Needed only if llama-server runs with `--api-key`. Client requests pass their own `Authorization` header through untouched. |

## Storage

| Key | Default | Meaning |
| --- | --- | --- |
| `SLOT_SAVE_DIR` | required | Directory for saved slot files. Must be exactly the directory passed to llama-server as `--slot-save-path`, because the shim sends llama-server a bare filename and llama-server joins it to its own path. The shim deletes any `.bin` here it does not know about. |

Put it on the SSD. Network shares work but make every save and restore a network transfer.

## Keys

| Key | Default | Meaning |
| --- | --- | --- |
| `CHAT_ID_HEADER` | `X-OpenWebUI-Chat-Id` | Request header carrying the conversation id. Any client can send it. |
| `TASK_HEADER` | `X-OpenWebUI-Task` | Request header whose non-empty value marks a side task (title, tags, follow-ups). Task requests are pinned but never saved. |
| `PERSIST_FALLBACK` | `true` | Save conversations that arrive without a chat id (keyed by a hash of system prompt + first user turn). `false` keeps them on the GPU only. |
| `MODEL_SLOTS` | empty | `model:slot` pairs, comma separated. Requests for a listed model id are pinned only within its slot(s); every other model never uses those slots. List a model twice to give it two slots. For LoRA proxies that map model ids to adapters, see [llama-server.md](llama-server.md). The shim refuses to start if a listed slot does not exist or if every slot is reserved. |

Both headers are matched case-insensitively. If the chat id header is absent, the shim also looks for `metadata.chat_id`
and `metadata.task` in the JSON body, for clients that forward Open WebUI's metadata object.

## Seeds for new chats

| Key | Default | Meaning |
| --- | --- | --- |
| `SEED_NEW_CHATS` | `false` | `true` starts every new chat from a saved copy of its prompt prefix (the leading system messages and the tool list) instead of prefilling it. The first new chat with a given prefix writes the seed file when its first reply ends; every later new chat with the same prefix restores it. How it works and what defeats it: [architecture.md](architecture.md#seeds-for-new-chats). |
| `SEED_MIN_CHARS` | `4000` | A prefix shorter than this (system text plus tool definitions, counted as JSON characters) gets no seed. A short prompt prefills in less time than a seed is worth on disk. |

Seed files live in `SLOT_SAVE_DIR` beside the conversation files and count toward `MAX_BYTES`. They are removed by `MAX_AGE_DAYS`
and by the size limit like any other file; a seed that new chats keep using stays recent.

## Saving

| Key | Default | Meaning |
| --- | --- | --- |
| `SAVE_ON_EVICT` | `true` | Save a dirty slot before another conversation takes it. `false` relies on the idle save alone. |
| `IDLE_SAVE_SECONDS` | `120` | A dirty slot idle this long is saved in the background. Lower values keep SSD fresher at the cost of more writes while a user is typing. |

## Budget and cleanup

| Key | Default | Meaning |
| --- | --- | --- |
| `MAX_AGE_DAYS` | `30` | Files unused for longer are deleted on the next sweep. The only cleanup that applies to hash-keyed files. Fractions allowed. |
| `MAX_BYTES` | `50G` | After age cleanup, least recently used files are deleted until the directory is under this. Accepts `K`, `M`, `G`, `T` suffixes or a plain byte count. |
| `RECONCILE_INTERVAL_MINUTES` | `60` | How often the sweep runs inside the shim. `0` disables the timer; run `ssd_cache_shim.py --reconcile` from a scheduler instead. |
| `OPENWEBUI_URL` | empty | Base URL of Open WebUI as seen from the shim's host, for example `http://localhost:3000`. |
| `OPENWEBUI_API_KEY` | empty | API key whose user can read the chats. With both set, each Open WebUI-keyed file is checked with `GET /api/v1/chats/{id}` and deleted when Open WebUI says the chat is not there (it answers 401 for that, or 404). The key is verified against the chat list first, so a bad key aborts the sweep instead of deleting everything. Use an admin key on a multi-user install: a non-admin key cannot see other users' chats, and their files would be treated as deleted. Without URL and key, only age and size cleanup run. |

## Logging

| Key | Default | Meaning |
| --- | --- | --- |
| `LOG_LEVEL` | `info` | `debug` logs every key-to-slot decision. `info` logs saves, restores, evictions and sweeps. |

Logs go to stdout, one line per event. The launchers and service units redirect them to a file.
