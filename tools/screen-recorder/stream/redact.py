"""Turns a `recorder stream` recording into a fixture for crates/stream: the lines from the CLI
(`<name>.jsonl`) and to it (`<name>.stdin.jsonl`), with what names the person who recorded it
taken out. Nothing else is changed, so the app's parser reads the fixture as it read the stream.

    python -I redact.py <recording folder> <fixture folder> <name>...
    python -I redact.py --again <fixture folder> <name>...

Taken out: the account's e-mail and organisation in the `initialize` reply, the home folder in
every path, the person's own skills, commands and agents (anything described "(user)" or found
in the account's skills folder) and the MCP servers' names, wherever they stand: the server list
of `system/init`, the `mcp__<server>__<tool>` tool names (`tools`, /context's table and its
`server_name`s), the `mcp_status` reply (names, server info, and each server's command, arguments,
address and variables) and any other text. Each server gets one alias per recording (`mcp-1`,
...), the same in all those places. `probe`, the recordings' own test server, is kept. Long lists
in the `initialize` reply (commands, agents, models) are kept to their first entries.

Every skill, plugin and marketplace not built into Claude Code gets a neutral alias too (second
review, 2026-12-02): the skills synced from claude.ai (`anthropic-skills:<name>`, those with the
source `syncedSkills`, those in the account's `skills\\synced` folder; `synced-skill-1`, ...) in
the skill and command lists, /context's table, `skillFrontmatter` and their paths; each plugin
whose path is not `builtin` (`plugin-1`, ...), its marketplace (`marketplace-1`), its source
(`plugin-1@marketplace-1`), its folder (under `C:\\Users\\me\\.claude\\plugins`) and its skills
(`plugin-1:plugin-skill-1`, and their aliases); and the shell's path, which named the person's
package manager. Claude Code's own (the `builtin` plugins, the bundled skills, its commands) and
the recordings' own (`probe-skill`, from tools/screen-recorder/stream/files) are kept.

`--again` takes the MCP server names out of fixtures already redacted (the first redaction left
them in tool names, /context output and `mcp_status` replies), on the raw text of each line so
that nothing else changes (a line with an `mcp_status` reply is written again from its JSON, its
servers' commands taken out). Server names already aliased are kept. It also gives the skills,
plugins and marketplaces above their aliases, line by line from its JSON (every line of a
fixture reads back to the same text, so only those values change)."""
import json
import os
import re
import sys

sys.stdout.reconfigure(encoding="utf-8")
home = os.path.expanduser("~")
user = os.path.basename(home)
own_skills = set()
for folder in (os.path.join(home, ".claude", "skills"), os.path.join(home, ".claude", "agents")):
    if os.path.isdir(folder):
        own_skills.update(n.removesuffix(".md") for n in os.listdir(folder))
own_skills.discard("synced")
# The skills synced from claude.ai: `skills\synced\<organisation>_<account>\<skill>`.
synced_on_disk = set()
synced_root = os.path.join(home, ".claude", "skills", "synced")
if os.path.isdir(synced_root):
    for org in os.listdir(synced_root):
        folder = os.path.join(synced_root, org)
        if os.path.isdir(folder):
            synced_on_disk.update(n for n in os.listdir(folder) if os.path.isdir(os.path.join(folder, n)))

# The namespace Claude Code gives skills synced from claude.ai (its own word, kept).
SYNCED = "anthropic-skills"
# The shell's path names the person's package manager; Claude Code reads it, the app does not.
PWSH = "C:\\Program Files\\PowerShell\\7\\pwsh.exe"
NAME = r"[A-Za-z0-9_.-]"
# The output styles folder every fixture shows, whatever config folder the run used.
STYLES = "C:\\Users\\me\\.claude\\output-styles"


class Names:
    """What a recording names that the person installed: synced skills, plugins (not `builtin`),
    their marketplaces, folders and skills; each with its alias."""

    def __init__(self):
        self.synced = set()
        self.plugins = {}  # name -> (marketplace, path)
        self.plugin_skills = set()
        self.builtin = set()
        self.alias = {}

    def note_plugins(self, v):
        if isinstance(v, dict):
            for k, x in v.items():
                if k == "plugins" and isinstance(x, list):
                    for p in x:
                        if not isinstance(p, dict) or not isinstance(p.get("name"), str):
                            continue
                        source = str(p.get("source", ""))
                        if p.get("path") == "builtin" or source.endswith("@builtin") or p["name"].startswith("plugin-"):
                            continue
                        market = source.split("@", 1)[1] if "@" in source else None
                        self.plugins[p["name"]] = (market, p.get("path"))
                self.note_plugins(x)
        elif isinstance(v, list):
            for x in v:
                self.note_plugins(x)

    def note_skill(self, name, synced=False):
        if not isinstance(name, str) or not name:
            return
        if ":" in name:
            ns, rest = name.split(":", 1)
            if ns == SYNCED and not rest.startswith("synced-skill-"):
                self.synced.add(rest)
            elif ns in self.plugins:
                self.plugin_skills.add(rest)
        elif synced and not name.startswith("synced-skill-"):
            self.synced.add(name)

    def note(self, v, key=None):
        if isinstance(v, dict):
            if v.get("source") == "syncedSkills":
                self.note_skill(v.get("name"), synced=True)
            for k, x in v.items():
                if k in ("skills", "slash_commands", "terminal_slash_commands") and isinstance(x, list):
                    for n in x:
                        self.note_skill(n)
                if k == "commands" and isinstance(x, list):
                    for c in x:
                        if isinstance(c, dict):
                            self.note_skill(c.get("name"))
                self.note(x, k)
        elif isinstance(v, list):
            for x in v:
                self.note(x, key)
        elif isinstance(v, str):
            for m in re.findall(r"synced[\\/]+org_account[\\/]+(" + NAME + r"+)[\\/]", v):
                if not m.startswith("synced-skill-"):
                    self.synced.add(m)
            for m in re.findall(re.escape(SYNCED) + r":(" + NAME + r"+)", v):
                if not m.startswith("synced-skill-"):
                    self.synced.add(m)
            # /context's table: `| <skill> | claude.ai sync | ~70 |`.
            for m in re.findall(r"\|\s*(" + NAME + r"+)\s*\|\s*claude\.ai sync\s*\|", v):
                if not m.startswith("synced-skill-"):
                    self.synced.add(m)
            # A synced skill named in any other text, if it is not a plain word (`pdf`, `docs`).
            for s in synced_on_disk:
                if self.bare(s) and re.search("(?<!" + NAME + ")" + re.escape(s) + "(?!" + NAME + ")", v):
                    self.synced.add(s)

    def note_builtin(self, v):
        """Claude Code's own skills and commands: bare in its lists (a synced or plugin skill has
        its namespace), `builtin` in the command list, `built-in` in /context's."""
        if isinstance(v, dict):
            if v.get("builtin") is True or v.get("source") == "built-in":
                if isinstance(v.get("name"), str):
                    self.builtin.add(v["name"])
            for k, x in v.items():
                if k in ("skills", "slash_commands", "terminal_slash_commands") and isinstance(x, list):
                    self.builtin.update(n for n in x if isinstance(n, str) and ":" not in n)
                self.note_builtin(x)
        elif isinstance(v, list):
            for x in v:
                self.note_builtin(x)

    def bare(self, name):
        """A synced skill on disk whose bare name is taken out of any text: one that is not a plain
        word and not also one of Claude Code's own (`deep-research` is both)."""
        return name in synced_on_disk and "-" in name and name not in self.builtin

    def finish(self):
        """Aliases, numbered by name, for what the recording names: every recording of one account
        gets the same."""
        for n, s in enumerate(sorted(self.synced)):
            self.alias[("synced", s)] = f"synced-skill-{n + 1}"
        markets = sorted({m for m, _ in self.plugins.values() if m})
        for n, m in enumerate(markets):
            self.alias[("market", m)] = f"marketplace-{n + 1}"
        for n, p in enumerate(sorted(self.plugins)):
            self.alias[("plugin", p)] = f"plugin-{n + 1}"
        for n, s in enumerate(sorted(self.plugin_skills)):
            self.alias[("plugin-skill", s)] = f"plugin-skill-{n + 1}"
        return self

    def text(self, s):
        """Every name in free text, only where its form says what it is."""
        for (kind, name), alias in self.alias.items():
            word = re.escape(name)
            if kind == "synced":
                s = re.sub(re.escape(SYNCED) + ":" + word + "(?!" + NAME + ")", f"{SYNCED}:{alias}", s)
                s = re.sub(r"(synced[\\/]+org_account[\\/]+)" + word + r"(?=[\\/])", lambda m: m.group(1) + alias, s)
                s = re.sub(r"(\|\s*)" + word + r"(\s*\|\s*claude\.ai sync\s*\|)", lambda m: m.group(1) + alias + m.group(2), s)
                if self.bare(name):
                    s = re.sub("(?<!" + NAME + ")" + word + "(?!" + NAME + ")", alias, s)
        for p, (market, path) in self.plugins.items():
            pa = self.alias[("plugin", p)]
            if isinstance(path, str) and path:
                s = s.replace(path, f"C:\\Users\\me\\.claude\\plugins\\{pa}")
            for skill in self.plugin_skills:
                sa = self.alias[("plugin-skill", skill)]
                s = re.sub("(?<!" + NAME + ")" + re.escape(f"{p}:{skill}") + "(?!" + NAME + ")", f"{pa}:{sa}", s)
            if market:
                s = re.sub("(?<!" + NAME + ")" + re.escape(market) + "(?!" + NAME + ")", self.alias[("market", market)], s)
            s = re.sub("(?<!" + NAME + ")" + re.escape(p) + "(?!" + NAME + ")", pa, s)
        return s

    def scrub(self, v, key=None, synced_entry=False, plugin_command=False):
        """`text` on every string, and the values whose place says what they are: a synced
        skill's bare name, a plugin skill's aliases, the shell's path."""
        if isinstance(v, dict):
            synced = v.get("source") == "syncedSkills"
            name = v.get("name")
            command = isinstance(name, str) and ":" in name and name.split(":", 1)[0] in self.plugins
            out = {}
            for k, x in v.items():
                if k == "powershell_path" and isinstance(x, str):
                    out[k] = PWSH
                else:
                    out[k] = self.scrub(x, k, synced and k == "name", command and k == "aliases")
            return out
        if isinstance(v, list):
            return [self.scrub(x, key, False, plugin_command) for x in v]
        if isinstance(v, str):
            if synced_entry and ("synced", v) in self.alias:
                return self.alias[("synced", v)]
            if plugin_command and ("plugin-skill", v) in self.alias:
                return self.alias[("plugin-skill", v)]
            return self.text(v).replace("C:\\Users\\me\\scoop\\shims\\pwsh.exe", PWSH)
        return v

    def left(self, text):
        """The original names still in `text`."""
        found = [f"{SYNCED}:{s}" for s in self.synced if f"{SYNCED}:{s}" in text]
        found += [p for p in self.plugins if re.search("(?<!" + NAME + ")" + re.escape(p) + "(?!" + NAME + ")", text)]
        found += [m for m, _ in self.plugins.values() if m and m in text]
        return found


def names_of(values):
    """The installed skills and plugins named in a recording's lines (both files), parsed."""
    names = Names()
    for v in values:
        names.note_plugins(v)
        names.note_builtin(v)
    for v in values:
        names.note(v)
    return names.finish()


def lines_of(folder, name):
    """Each file of a recording: its extension and its lines, without their ends."""
    out = []
    for ext in (".jsonl", ".stdin.jsonl"):
        path = os.path.join(folder, name + ext)
        if os.path.exists(path):
            out.append((ext, open(path, encoding="utf-8", newline="").read().split("\n")))
    return out


def parsed(line):
    """A line's JSON object, or `None` for a line that is not one."""
    try:
        v = json.loads(line)
    except json.JSONDecodeError:
        return None
    return v if isinstance(v, (dict, list)) else None


def dump(v):
    return json.dumps(v, ensure_ascii=False, separators=(",", ":"))


ALIAS = re.compile(r"^mcp-\d+$")
# The recordings' own MCP server (tools/screen-recorder/stream/files): nobody's to hide.
KEEP = {"probe"}
# What an `mcp_status` reply's server config holds that names the person's programs and folders.
CONFIG = {"command": "server-command", "args": [], "url": "https://example.com/mcp", "env": {}, "headers": {}, "id": "mcpsrv_00000000000000000000000000", "cwd": "C:\\Users\\me"}
TOOL = re.compile(r"mcp__([A-Za-z0-9_.-]+?)__")


def tool_form(name):
    """A server's name as Claude Code writes it in its tools' names (`claude.ai X` -> `claude_ai_X`)."""
    return re.sub(r"[^A-Za-z0-9_-]", "_", name)


def note_server(mcp, name):
    """The alias of server `name`, the same for its tool-name form."""
    if not isinstance(name, str) or not name or name in KEEP:
        return name
    if ALIAS.match(name):
        mcp.setdefault(name, name)
        return name
    alias = mcp.get(name) or mcp.get(tool_form(name))
    if alias is None:
        aliases = {a for a in mcp.values()}
        n = 1
        while f"mcp-{n}" in aliases:
            n += 1
        alias = f"mcp-{n}"
    mcp[name] = alias
    mcp[tool_form(name)] = alias
    return alias


def collect(v, mcp):
    """Every MCP server name in a line, in the order the server list gives them first."""
    if isinstance(v, dict):
        for key in ("mcp_servers", "mcpServers"):
            servers = v.get(key)
            if isinstance(servers, list):
                for s in servers:
                    if isinstance(s, dict):
                        alias = note_server(mcp, s.get("name"))
                        info = s.get("serverInfo")
                        if isinstance(info, dict) and isinstance(info.get("name"), str) and alias != info["name"]:
                            mcp.setdefault(info["name"], alias)
        for k, x in v.items():
            if k in ("server_name", "serverName"):
                note_server(mcp, x)
            collect(x, mcp)
    elif isinstance(v, list):
        for x in v:
            collect(x, mcp)
    elif isinstance(v, str):
        for name in TOOL.findall(v):
            note_server(mcp, name)


def scrub_servers(s, mcp):
    """Each server name (whole, not inside another word) replaced by its alias."""
    for name in sorted((n for n in mcp if not ALIAS.match(n)), key=len, reverse=True):
        s = re.sub(r"(?<![A-Za-z0-9])" + re.escape(name) + r"(?![A-Za-z0-9])", mcp[name], s, flags=re.IGNORECASE)
    return s


def scrub_configs(v):
    """Each server's command, arguments, address and variables in an `mcp_status` reply."""
    if isinstance(v, dict):
        out = {}
        for k, x in v.items():
            if k == "mcpServers" and isinstance(x, list):
                x = [
                    {**s, "config": {k2: CONFIG.get(k2, y) for k2, y in s["config"].items()}}
                    if isinstance(s, dict) and isinstance(s.get("config"), dict)
                    else s
                    for s in x
                ]
            out[k] = scrub_configs(x)
        return out
    if isinstance(v, list):
        return [scrub_configs(x) for x in v]
    return v


def scrub_text(s, mcp=None):
    if mcp:
        s = scrub_servers(s, mcp)
    s = s.replace(home, "C:\\Users\\me").replace(home.replace("\\", "/"), "C:/Users/me")
    s = re.sub(r"[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}", "me@example.com", s)
    # Synced skills sit under a folder named after the organisation and the account.
    s = re.sub(r"synced([\\/]+)[0-9a-f-]{36}_[0-9a-f-]{36}", r"synced\1org_account", s)
    # A further account's config folder (Switch's `.claude-accounts\<name>\cli`) names the account.
    s = re.sub(r"\.claude-accounts([\\/]+)[^\\/\"]+[\\/]+cli(?=[\\/])", ".claude", s)
    for n, name in enumerate(sorted(own_skills)):
        s = s.replace(name, f"own-skill-{n + 1}")
    return s.replace(f"\\{user}\\", "\\me\\").replace(f"-{user}-", "-me-")


def scrub(v, mcp):
    if isinstance(v, dict):
        v = scrub_configs(v) if "mcpServers" in json.dumps(v) else v
        out = {}
        for k, x in v.items():
            if k == "account" and isinstance(x, dict):
                x = {**x, "email": "me@example.com", "organization": "me@example.com's Organization"}
            elif k in ("stored_login_organization_uuid", "accountUuid", "organizationUuid"):
                x = "00000000-0000-4000-8000-000000000000"
            elif k in ("slash_commands", "skills", "terminal_slash_commands") and isinstance(x, list):
                x = [n for n in x if not (isinstance(n, str) and n in own_skills)]
            elif k in ("commands", "agents") and isinstance(x, list) and x and isinstance(x[0], dict):
                x = [c for c in x if c.get("name") not in own_skills and "(user)" not in str(c.get("description", ""))][:12]
            elif k == "user_output_styles_dir" and isinstance(x, str):
                # A run with its own config folder (the Auto recordings) names a temp folder.
                x = STYLES
            elif k == "models" and isinstance(x, list):
                x = x[:4]
            elif k == "mcp_servers" and isinstance(x, list):
                x = [{**s, "name": note_server(mcp, s.get("name"))} if isinstance(s, dict) else s for s in x]
            out[k] = scrub(x, mcp)
        return out
    if isinstance(v, list):
        return [scrub(x, mcp) for x in v]
    if isinstance(v, str):
        return scrub_text(v, mcp)
    return v


def servers_of(src, name):
    """The MCP servers a recording names, with their aliases (both files, server list first)."""
    mcp = {}
    for ext in (".jsonl", ".stdin.jsonl"):
        path = os.path.join(src, name + ext)
        if os.path.exists(path):
            for line in open(path, encoding="utf-8"):
                try:
                    collect(json.loads(line), mcp)
                except json.JSONDecodeError:
                    for server in TOOL.findall(line):
                        note_server(mcp, server)
    return mcp


def again(folder, name):
    """Takes the MCP server names out of a fixture redacted before, on the raw text only; then the
    installed skills and plugins, line by line from its JSON."""
    mcp = servers_of(folder, name)
    files = lines_of(folder, name)
    names = names_of([v for _, lines in files for v in map(parsed, lines) if v is not None])
    for ext, old in files:
        path = os.path.join(folder, name + ext)
        text = "\n".join(old)
        lines = []
        for line in old:
            if '"mcpServers"' in line:
                line = dump(scrub_configs(json.loads(line)))
            lines.append(line)
        lines = scrub_servers("\n".join(lines), mcp).split("\n")
        for n, line in enumerate(lines):
            v = parsed(line) if line else None
            if v is not None:
                lines[n] = dump(names.scrub(v))
            elif line:
                lines[n] = names.text(line)
        new = "\n".join(lines)
        if new != text:
            with open(path, "w", encoding="utf-8", newline="") as f:
                f.write(new)
        left = sorted({s for s in TOOL.findall(new) if not ALIAS.match(s)}) + names.left(new)
        print(f"{name}{ext}: {len([n for n in mcp if not ALIAS.match(n)])} server names, {len(names.alias)} other names" + (f"  STILL CONTAINS {left}" if left else ""))


def convert(src, dst, name):
    mcp = servers_of(src, name)
    files = []
    for ext, raw in lines_of(src, name):
        lines = []
        for line in raw:
            line = line.rstrip("\r")
            if not line:
                continue
            v = parsed(line)
            lines.append(scrub(v, mcp) if v is not None else scrub_text(line, mcp))
        files.append((ext, lines))
    names = names_of([v for _, lines in files for v in lines if not isinstance(v, str)])
    for ext, lines in files:
        lines = [names.text(v) if isinstance(v, str) else dump(names.scrub(v)) for v in lines]
        os.makedirs(dst, exist_ok=True)
        with open(os.path.join(dst, name + ext), "w", encoding="utf-8", newline="\n") as f:
            f.write("\n".join(lines) + "\n")
        text = "\n".join(lines)
        leftover = [w for w in (user, "@gmail") if w in text] + names.left(text)
        print(f"{name}{ext}: {len(lines)} lines" + (f"  STILL CONTAINS {leftover}" if leftover else ""))


if __name__ == "__main__":
    if sys.argv[1:2] == ["--again"]:
        for n in sys.argv[3:]:
            again(sys.argv[2], n)
    else:
        for n in sys.argv[3:]:
            convert(sys.argv[1], sys.argv[2], n)
