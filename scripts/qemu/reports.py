import os


def parse_reports(text):
    """Parse `[report] key=value` lines into (last-wins map, key events, mouse events)."""
    rep = {}
    key_events = []
    mouse_events = []
    for line in text.split("\n"):
        line = line.rstrip("\r")
        if not line.startswith("[report] "):
            continue
        body = line[len("[report] "):]
        if "=" not in body:
            continue
        key, value = body.split("=", 1)
        rep[key] = value
        if key == "input.key":
            parts = value.split(",")
            if len(parts) == 3:
                key_events.append({"key": parts[0], "state": parts[1], "source": parts[2]})
        elif key == "input.mouse":
            parts = value.split(",")
            if len(parts) == 4:
                try:
                    mouse_events.append(
                        {
                            "dx": int(parts[0]),
                            "dy": int(parts[1]),
                            "buttons": parts[2],
                            "source": parts[3],
                        }
                    )
                except ValueError:
                    pass
    return rep, key_events, mouse_events


def write_summary(result, run_dir):
    path = os.path.join(run_dir, "report.json")
    with open(path, "w", encoding="utf-8") as f:
        import json
        json.dump(result, f, indent=2, sort_keys=True)
    print(f"[run] report: {path}")
    return path
