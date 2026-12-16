// Makes text that came from outside (upstream pages, or an agent's notes) safe to place in an
// issue, a pull request or a prompt.
//
// Invariants: pure functions. The result never contains control characters, raw angle brackets,
// backticks or a working @mention, and is never longer than the limit given, so outside text
// cannot open or close markup, ping people or hide instructions in a fence.

/** One line of plain text, at most `max` characters. */
export function safeLine(text, max = 300) {
  const flat = String(text ?? "")
    .replace(/[\u0000-\u001f\u007f-\u009f\u200b-\u200f\u2028-\u202e\u2060-\u206f\ufeff]/g, " ")
    .replace(/\s+/g, " ")
    .trim()
    .replace(/</g, "(")
    .replace(/>/g, ")")
    .replace(/`/g, "'")
    .replace(/@/g, "(at)")
    .replace(/\|/g, "/")
    .replace(/[[\]]/g, "'");
  return flat.length > max ? `${flat.slice(0, max - 3)}...` : flat;
}

/** An https address that is safe to print as a link, or "" when it is anything else. */
export function safeUrl(text) {
  const value = String(text ?? "").trim();
  if (value.length > 500 || !/^https:\/\/[A-Za-z0-9.-]+(?::\d+)?(?:\/[A-Za-z0-9\-._~:/?#@!$&'*+,;=%]*)?$/.test(value)) return "";
  return value.replace(/[()]/g, (c) => encodeURIComponent(c));
}

/** JSON that cannot break out of a fence or a tag: <, >, & and backticks are \\u-escaped. */
export function safeJson(value) {
  return JSON.stringify(value, null, 2).replace(/[<>&`\u2028\u2029]/g, (c) => `\\u${c.charCodeAt(0).toString(16).padStart(4, "0")}`);
}
