// Fills in docs/benchmarks.md from the histories that CI keeps on gh-pages.
const show = async (design) => {
  const place = document.getElementById(`${design}-results`);
  const site = `https://gpu-eda.github.io/Jacquard/bench-data/${design}.json`;
  const answer = await fetch(site);
  if (!answer.ok) return;
  const history = (await answer.json()).reverse();
  if (history.length === 0) return;

  const table = (head, rows) => {
    const made = document.createElement("table");
    for (const [cells, kind] of [[head, "th"], ...rows.map((row) => [row, "td"])]) {
      const line = made.insertRow();
      for (const cell of cells) {
        line.appendChild(document.createElement(kind)).textContent = cell;
      }
    }
    return made;
  };
  const text = (kind, words) => {
    const made = document.createElement(kind);
    made.textContent = words;
    return made;
  };

  const latest = history[0];
  const names = Object.keys(latest.us_per_cycle);
  const speed = (run, name) => run.us_per_cycle[name]?.toFixed(2) ?? "";
  place.replaceChildren(
    text("p", `Commit ${latest.commit.slice(0, 8)}, ${latest.date}, on an ${latest.machine}:`),
    table(["", "µs per cycle"], names.map((name) => [name, speed(latest, name)])),
    text("p", "The last 20 merges, in µs per cycle:"),
    table(
      ["Date", "Commit", ...names],
      history.slice(0, 20).map((run) => [
        run.date,
        run.commit.slice(0, 8),
        ...names.map((name) => speed(run, name)),
      ]),
    ),
  );
};
show("rocket");
show("rocket-dhrystone");
show("fft");
