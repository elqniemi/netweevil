#!/usr/bin/env python3
"""Compare the netweevil-vrp solver with PyVRP on standard instances.

For each instance and seed the script runs both solvers for the same wall
time and reports the gap of each to the best-known solution.

  netweevil   one process with `--threads` search threads.
  PyVRP       single-threaded, so `--threads` processes run at once with
              different seeds. `pyvrp_best` is the best of them (the same
              cores for the same wall time), `pyvrp_one` is the first
              process alone.

The script makes what it needs under `--data-dir` (default `datasets/vrp-bench`):
a `uv` virtual environment with the pinned PyVRP, and a clone of
https://github.com/PyVRP/Instances with the instances and the best-known
solutions. It builds the `vrp_bench` example in release mode.

Run it on an idle machine: both solvers stop on wall time, so other load
changes the result. The report states the load average at the start.

    scripts/benchmark_vrp_pyvrp.py --time 30 --seeds 1 2 3 --out vrp-bench.md
"""

import argparse
import json
import os
from pathlib import Path
import re
import statistics
import subprocess
import sys
import time

PYVRP_VERSION = "0.14.1"
INSTANCES_URL = "https://github.com/PyVRP/Instances.git"

# name -> (directory in the instance repository, netweevil rounding,
#          PyVRP round_func, divisor of PyVRP costs, divisor of the cost in
#          the .sol file, instances)
SETS = {
    "cvrp": (
        "CVRP",
        "nearest",
        "round",
        1.0,
        1.0,
        ["X-n101-k25", "X-n204-k19", "X-n303-k21", "X-n401-k29", "X-n502-k39", "X-n1001-k43"],
    ),
    "solomon": (
        "VRPTW/Solomon",
        "dimacs",
        "dimacs",
        10.0,
        1.0,
        ["C101", "R101", "R112", "RC101", "RC108", "R201", "R211", "RC208"],
    ),
    "gh": (
        "VRPTW/GH200",
        "dimacs",
        "dimacs",
        10.0,
        1.0,
        ["C1_2_1", "R1_2_1", "RC1_2_1", "R2_2_1", "RC2_2_1"],
    ),
    "gh1000": (
        "VRPTW",
        "dimacs",
        "dimacs",
        10.0,
        1.0,
        ["C1_10_1", "R1_10_1", "RC2_10_1"],
    ),
    "multitrip": (
        "MTVRPTWR",
        "dimacs",
        "dimacs",
        10.0,
        10.0,
        ["C201R0.25", "R201R0.25", "RC201R0.5", "R211R0.75", "C2_2_01R0.25", "R2_2_01R0.25"],
    ),
}

PYVRP_WORKER = r"""
import json, sys
from multiprocessing import Pool

def one(job):
    path, round_func, seconds, seed = job
    from pyvrp import read, solve
    from pyvrp.stop import MaxRuntime
    data = read(path, round_func=round_func)
    result = solve(data, stop=MaxRuntime(seconds), seed=seed, display=False)
    return [result.cost() if result.is_feasible() else None, result.num_iterations]

if __name__ == "__main__":
    path, round_func, seconds, processes = sys.argv[1], sys.argv[2], float(sys.argv[3]), int(sys.argv[4])
    seeds = [int(seed) for seed in sys.argv[5:]]
    with Pool(processes) as pool:
        print(json.dumps(pool.map(one, [(path, round_func, seconds, seed) for seed in seeds])))
"""


def best_known(solution_text, divisor=1.0):
    """Cost of a CVRPLIB solution file, or None when it states none."""
    found = None
    for line in solution_text.splitlines():
        match = re.match(r"\s*cost\s*:?\s*([0-9.eE+-]+)\s*$", line, re.IGNORECASE)
        if match:
            found = float(match.group(1)) / divisor
    return found


def gap_percent(cost, reference):
    """How far `cost` is above `reference`, in percent; None without a cost."""
    if cost is None or reference is None or reference <= 0:
        return None
    return (cost - reference) / reference * 100.0


def parse_bench_line(line):
    """One output line of the `vrp_bench` example."""
    fields = line.split()
    if len(fields) != 7:
        raise ValueError(f"unexpected vrp_bench output: {line!r}")
    name, cost, feasible, iterations, seconds, best_at, violations = fields
    valid = feasible == "true" and violations == "0"
    return {
        "name": name,
        "cost": float(cost) if valid else None,
        "iterations": int(iterations),
        "seconds": float(seconds),
        "best_at_s": float(best_at),
    }


def pyvrp_seeds(seed, processes):
    """Distinct seeds of the PyVRP processes of one run."""
    return [seed * 1000 + index for index in range(processes)]


def mean(values):
    values = [value for value in values if value is not None]
    return statistics.fmean(values) if values else None


def summarize(rows):
    """Mean gaps per instance over its seeds, then per set over instances."""
    instances = {}
    for row in rows:
        instances.setdefault((row["set"], row["instance"]), []).append(row)
    table = []
    for (set_name, instance), runs in instances.items():
        table.append(
            {
                "set": set_name,
                "instance": instance,
                "best_known": runs[0]["best_known"],
                "runs": len(runs),
                "netweevil_gap": mean(run["netweevil_gap"] for run in runs),
                "pyvrp_best_gap": mean(run["pyvrp_best_gap"] for run in runs),
                "pyvrp_one_gap": mean(run["pyvrp_one_gap"] for run in runs),
                "netweevil_failed": sum(run["netweevil_cost"] is None for run in runs),
                "pyvrp_failed": sum(run["pyvrp_best_cost"] is None for run in runs),
            }
        )
    sets = {}
    for entry in table:
        sets.setdefault(entry["set"], []).append(entry)
    totals = [
        {
            "set": set_name,
            "instances": len(entries),
            "netweevil_gap": mean(entry["netweevil_gap"] for entry in entries),
            "pyvrp_best_gap": mean(entry["pyvrp_best_gap"] for entry in entries),
            "pyvrp_one_gap": mean(entry["pyvrp_one_gap"] for entry in entries),
            "netweevil_wins": sum(
                1
                for entry in entries
                if entry["netweevil_gap"] is not None
                and entry["pyvrp_best_gap"] is not None
                and entry["netweevil_gap"] < entry["pyvrp_best_gap"] - 1e-9
            ),
            "pyvrp_wins": sum(
                1
                for entry in entries
                if entry["netweevil_gap"] is not None
                and entry["pyvrp_best_gap"] is not None
                and entry["pyvrp_best_gap"] < entry["netweevil_gap"] - 1e-9
            ),
        }
        for set_name, entries in sets.items()
    ]
    return table, totals


def percent(value):
    return "-" if value is None else f"{value:+.2f}%"


def render(table, totals, settings):
    lines = [
        "# netweevil-vrp against PyVRP",
        "",
        f"PyVRP {settings['pyvrp']}, {settings['time_s']:g} s wall time per run, "
        f"{settings['threads']} threads (netweevil) and {settings['threads']} processes (PyVRP), "
        f"seeds {settings['seeds']}.",
        f"Load average at the start: {settings['load']}. Processors: {settings['processors']}.",
        "",
        "Gaps are to the best-known cost; lower is better. `pyvrp best` is the best of the",
        "parallel PyVRP processes, `pyvrp one` is one process.",
        "",
        "| set | instance | best known | netweevil | pyvrp best | pyvrp one |",
        "|---|---|---:|---:|---:|---:|",
    ]
    for entry in table:
        notes = ""
        if entry["netweevil_failed"]:
            notes += f" (netweevil infeasible in {entry['netweevil_failed']} runs)"
        if entry["pyvrp_failed"]:
            notes += f" (pyvrp infeasible in {entry['pyvrp_failed']} runs)"
        lines.append(
            f"| {entry['set']} | {entry['instance']}{notes} | {entry['best_known']:g} | "
            f"{percent(entry['netweevil_gap'])} | {percent(entry['pyvrp_best_gap'])} | "
            f"{percent(entry['pyvrp_one_gap'])} |"
        )
    lines += [
        "",
        "| set | instances | netweevil | pyvrp best | pyvrp one | netweevil better | pyvrp better |",
        "|---|---:|---:|---:|---:|---:|---:|",
    ]
    for total in totals:
        lines.append(
            f"| {total['set']} | {total['instances']} | {percent(total['netweevil_gap'])} | "
            f"{percent(total['pyvrp_best_gap'])} | {percent(total['pyvrp_one_gap'])} | "
            f"{total['netweevil_wins']} | {total['pyvrp_wins']} |"
        )
    return "\n".join(lines) + "\n"


def run(command, **kwargs):
    return subprocess.run(command, check=True, text=True, **kwargs)


def prepare(data_dir, repository, skip_build):
    data_dir.mkdir(parents=True, exist_ok=True)
    venv = data_dir / ".venv"
    python = venv / "bin" / "python"
    if not python.exists():
        run(["uv", "venv", str(venv)])
    installed = subprocess.run(
        [str(python), "-c", "from importlib.metadata import version; print(version('pyvrp'))"], capture_output=True, text=True
    )
    if installed.stdout.strip() != PYVRP_VERSION:
        run(["uv", "pip", "install", "--python", str(python), f"pyvrp=={PYVRP_VERSION}"])
    instances = data_dir / "pyvrp-instances"
    if not instances.exists():
        run(["git", "clone", "--depth", "1", INSTANCES_URL, str(instances)])
    binary = repository / "target" / "release" / "examples" / "vrp_bench"
    if not skip_build or not binary.exists():
        run(
            ["cargo", "build", "--release", "-p", "netweevil-vrp", "--example", "vrp_bench"],
            cwd=repository,
        )
    worker = data_dir / "pyvrp_worker.py"
    worker.write_text(PYVRP_WORKER)
    return python, instances, binary, worker


def main():
    repository = Path(__file__).resolve().parent.parent
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--data-dir", type=Path, default=repository / "datasets" / "vrp-bench")
    parser.add_argument("--time", type=float, default=10.0, help="wall time per run in seconds")
    parser.add_argument("--threads", type=int, default=16)
    parser.add_argument("--seeds", type=int, nargs="+", default=[1, 2, 3])
    parser.add_argument("--sets", nargs="+", choices=sorted(SETS), default=sorted(SETS))
    parser.add_argument("--instances", nargs="+", help="only these instance names")
    parser.add_argument("--skip-build", action="store_true", help="use the vrp_bench binary that is there")
    parser.add_argument("--out", type=Path, help="write the report here (.md) and the runs next to it (.json)")
    args = parser.parse_args()

    python, instances, binary, worker = prepare(args.data_dir, repository, args.skip_build)
    settings = {
        "pyvrp": PYVRP_VERSION,
        "time_s": args.time,
        "threads": args.threads,
        "seeds": args.seeds,
        "load": " ".join(f"{value:.1f}" for value in os.getloadavg()),
        "processors": os.cpu_count(),
    }
    rows = []
    for set_name in args.sets:
        directory, rounding, round_func, pyvrp_divisor, sol_divisor, names = SETS[set_name]
        for name in names:
            if args.instances and name not in args.instances:
                continue
            path = instances / directory / f"{name}.vrp"
            reference = best_known((instances / directory / f"{name}.sol").read_text(), sol_divisor)
            for seed in args.seeds:
                started = time.monotonic()
                ours = parse_bench_line(
                    run(
                        [
                            str(binary),
                            "--time", str(args.time),
                            "--threads", str(args.threads),
                            "--seed", str(seed),
                            "--round", rounding,
                            str(path),
                        ],
                        capture_output=True,
                    ).stdout.strip()
                )
                ours_wall = time.monotonic() - started
                started = time.monotonic()
                theirs = json.loads(
                    run(
                        [str(python), "-I", str(worker), str(path), round_func, str(args.time), str(args.threads)]
                        + [str(value) for value in pyvrp_seeds(seed, args.threads)],
                        capture_output=True,
                    ).stdout
                )
                theirs_wall = time.monotonic() - started
                costs = [None if cost is None else cost / pyvrp_divisor for cost, _ in theirs]
                feasible = [cost for cost in costs if cost is not None]
                row = {
                    "set": set_name,
                    "instance": name,
                    "seed": seed,
                    "best_known": reference,
                    "netweevil_cost": ours["cost"],
                    "netweevil_iterations": ours["iterations"],
                    "netweevil_wall_s": round(ours_wall, 2),
                    "pyvrp_best_cost": min(feasible) if feasible else None,
                    "pyvrp_one_cost": costs[0],
                    "pyvrp_iterations_one": theirs[0][1],
                    "pyvrp_wall_s": round(theirs_wall, 2),
                }
                row["netweevil_gap"] = gap_percent(row["netweevil_cost"], reference)
                row["pyvrp_best_gap"] = gap_percent(row["pyvrp_best_cost"], reference)
                row["pyvrp_one_gap"] = gap_percent(row["pyvrp_one_cost"], reference)
                rows.append(row)
                print(
                    f"{set_name} {name} seed {seed}: netweevil {percent(row['netweevil_gap'])}, "
                    f"pyvrp best {percent(row['pyvrp_best_gap'])}, one {percent(row['pyvrp_one_gap'])}",
                    file=sys.stderr,
                    flush=True,
                )
    table, totals = summarize(rows)
    report = render(table, totals, settings)
    print(report)
    if args.out:
        args.out.write_text(report)
        args.out.with_suffix(".json").write_text(
            json.dumps({"settings": settings, "runs": rows, "instances": table, "sets": totals}, indent=2) + "\n"
        )


if __name__ == "__main__":
    main()
