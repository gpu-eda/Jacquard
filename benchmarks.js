// Fills in docs/benchmarks.md from the histories that the weekly run keeps on gh-pages.
const labels = {
  "cuda": "Jacquard, CUDA",
  "hip": "Jacquard, HIP",
  "metal": "Jacquard, Metal",
  "cpu-arm64": "Jacquard, CPU, 1 thread",
  "cpu-x64": "Jacquard, CPU, 1 thread",
  "verilator-1": "Verilator, 1 thread",
  "verilator-4": "Verilator, 4 threads",
  "verilator-rtl": "Verilator on the RTL, 1 thread",
};

const element = (kind, ...children) => {
  const made = document.createElement(kind);
  made.append(...children);
  return made;
};

const table = (head, rows) => {
  const line = (kind, cells) => element("tr", ...cells.map((cell) => element(kind, cell)));
  return element("table", line("th", head), ...rows.map((row) => line("td", row)));
};

const speed = (entry, name) => {
  const result = entry?.results[name];
  if (!result) return "";
  return result.runs ? Math.min(...result.runs).toFixed(2) : "no valid result";
};

const show = async (design) => {
  const site = `https://gpu-eda.github.io/Jacquard/bench-data/${design}.json`;
  const answer = await fetch(site);
  if (!answer.ok) return;
  // Results from before the weekly run have another format, and come from varying machines.
  const history = (await answer.json()).filter((entry) => entry.results).reverse();
  if (history.length === 0) return;

  // A machine that was offline keeps its last entry, with that one's commit.
  const runners = [...new Set(history.map((entry) => entry.runner))].sort();
  const columns = runners
    .map((runner) => history.find((entry) => entry.runner === runner))
    .flatMap((latest) => Object.keys(latest.results).map((name) => [latest, name]));
  const runs = [...new Set(history.map((entry) => entry.run))].slice(0, 20);
  document.getElementById(`${design}-results`).replaceChildren(
    table(
      ["Machine", "", "µs per cycle", "Commit", "Date"],
      columns.map(([latest, name]) => [
        latest.machine,
        labels[name] ?? name,
        speed(latest, name),
        latest.commit.slice(0, 8),
        latest.date,
      ]),
    ),
    element("p", "The last 20 runs, in µs per cycle:"),
    table(
      ["Date", "Commit", ...columns.map(([{ runner }, name]) => `${labels[name] ?? name} (${runner})`)],
      runs.map((run) => {
        const entries = history.filter((entry) => entry.run === run);
        return [
          entries[0].date,
          entries[0].commit.slice(0, 8),
          ...columns.map(([latest, name]) => {
            const entry = entries.find((entry) => entry.runner === latest.runner);
            const moved = entry && entry.machine !== latest.machine;
            return speed(entry, name) + (moved ? ` (on ${entry.machine})` : "");
          }),
        ];
      }),
    ),
  );
};
show("rocket-dhrystone");
show("fft");
