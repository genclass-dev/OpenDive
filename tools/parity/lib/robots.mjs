// robots.txt rules for the parity watcher.
//
// Invariants: pure functions. A path is allowed unless the group that applies to this client
// (its own product token when the file names it, otherwise "*") disallows it; the longest
// matching rule wins and Allow wins a tie, as in RFC 9309. An unreadable file is the caller's
// decision, not this module's.

function ruleToRegExp(pattern) {
  let source = "";
  for (const ch of pattern) {
    if (ch === "*") source += ".*";
    else if (ch === "$") source += "$";
    else source += ch.replace(/[.+?^{}()|[\]\\]/g, "\\$&");
  }
  return new RegExp(`^${source}`);
}

/**
 * Parses robots.txt text into groups: [{ agents: [lowercase tokens], rules: [{ allow, pattern }],
 * crawlDelay: seconds | null }].
 */
export function parseRobots(text) {
  const groups = [];
  let current = null;
  let lastWasAgent = false;
  for (const raw of String(text).replace(/\r\n?/g, "\n").split("\n")) {
    const line = raw.replace(/#.*$/, "").trim();
    if (!line) continue;
    const colon = line.indexOf(":");
    if (colon < 0) continue;
    const field = line.slice(0, colon).trim().toLowerCase();
    const value = line.slice(colon + 1).trim();
    if (field === "user-agent") {
      if (!current || !lastWasAgent) {
        current = { agents: [], rules: [], crawlDelay: null };
        groups.push(current);
      }
      current.agents.push(value.toLowerCase());
      lastWasAgent = true;
      continue;
    }
    lastWasAgent = false;
    if (!current) continue;
    if (field === "allow" || field === "disallow") {
      // An empty Disallow means "nothing is disallowed".
      if (value.length > 0) current.rules.push({ allow: field === "allow", pattern: value });
    } else if (field === "crawl-delay") {
      const seconds = Number(value);
      if (Number.isFinite(seconds) && seconds >= 0) current.crawlDelay = seconds;
    }
  }
  return groups;
}

function groupFor(groups, token) {
  const wanted = token.toLowerCase();
  const own = groups.filter((g) => g.agents.some((a) => a !== "*" && wanted.includes(a)));
  if (own.length > 0) return own;
  return groups.filter((g) => g.agents.includes("*"));
}

/**
 * Decides whether `path` (path plus query string) may be fetched by the client whose product
 * token is `token`. Returns { allowed, crawlDelay } with crawlDelay in seconds or null.
 */
export function checkRobots(groups, token, path) {
  const applicable = groupFor(groups, token);
  let best = null;
  let crawlDelay = null;
  for (const group of applicable) {
    if (group.crawlDelay !== null) crawlDelay = Math.max(crawlDelay ?? 0, group.crawlDelay);
    for (const rule of group.rules) {
      if (!ruleToRegExp(rule.pattern).test(path)) continue;
      const better =
        best === null ||
        rule.pattern.length > best.pattern.length ||
        (rule.pattern.length === best.pattern.length && rule.allow && !best.allow);
      if (better) best = rule;
    }
  }
  return { allowed: best === null ? true : best.allow, crawlDelay };
}
