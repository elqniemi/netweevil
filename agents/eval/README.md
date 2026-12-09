# MCP evaluation

These scripts drive the NetWeevil MCP server the way an agent does. They
measure how many round trips a task needs and how much text a model reads.

## Files

| File | Content |
|---|---|
| `mcp_client.py` | A small MCP client for stdio and Streamable HTTP. It speaks revision 2026-07-28 (stateless) and the `initialize` handshake of 2025-11-25. It has no dependencies outside the Python standard library. |
| `run_eval.py` | The tasks. Each task is the sequence of tool calls for one question, with a check of the answer. |
| `data/` | Small input files for the tasks: demand points, districts with inhabitants, candidate sites and delivery stops in Groningen. |
| `results/` | The transcripts and summaries of the last recorded runs. |

## Setup

The workspace needs the dataset `groningen` and, for the transit tasks, the
feed `groningen_ov`:

```bash
netweevil dataset import /data/groningen-latest.osm.pbf --name groningen
netweevil transit import /data/gtfs-nl.zip --name groningen_ov \
  --service-start 2026-12-10 --service-days 3
cargo build --release -p netweevil-cli
```

The transit tasks use the departure date in `run_eval.py`. Change it when
the feed has other service days.

## Run

```bash
# Read-only tasks over stdio.
python3 agents/eval/run_eval.py \
  --transcript agents/eval/results/transcript-stdio.md \
  --summary agents/eval/results/summary-stdio.json

# The tasks that change state. The import task needs the directory of the extract.
python3 agents/eval/run_eval.py --allow-write --import-dir /data

# Over Streamable HTTP, against a running `netweevil api serve`.
python3 agents/eval/run_eval.py --url http://127.0.0.1:8080/mcp

# With the handshake of the older revision.
python3 agents/eval/run_eval.py --revision 2025-11-25
```

The exit code is 0 when every task passes.

## What the numbers mean

- A round trip is one `tools/call` request and its result.
- Response characters count the text content of each tool result. This is
  the text that a model reads. Structured content repeats the same data and
  is not counted twice.
- Tokens are an estimate: characters divided by 4.
- The time of a call includes the server work and the transport.

The script does not use a language model. It shows what a model would read
and how many calls a correct plan needs. It does not show whether a model
finds that plan.
