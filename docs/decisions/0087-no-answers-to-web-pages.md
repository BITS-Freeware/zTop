# 0087 — The agent and the hub do not answer web pages

Date: 2026-12-23
Status: accepted

## Context

An agent or hub on plain loopback asks for no token, because only local
users can reach it. A browser reaches it too, on behalf of whatever page
is open in it. Browsers stop a page from reading another server's answers,
with two exceptions: a page may open a WebSocket to any address, and a
page may point its own domain name at 127.0.0.1 and then count as the same
site. Through either one a page could read the samples of a loopback agent,
process list included. It could not signal a process or list tokens,
because both need a token, and `--tls` serving was not affected.

## Decision

- A request with an `Origin` header that is not the server itself gets
  403, with and without TLS. No zTop client is a web page, and browsers
  always send `Origin` with a WebSocket.
- A server that asks for no token answers only requests whose `Host` is
  `localhost` or a loopback address; others get 421. A page that has
  pointed its own name at this machine still sends that name.
- With `--tls`, any `Host` is accepted: the pin and the token decide, and
  clients reach the server under names it does not know.
- One function in `ztop_agent::serving` decides, in front of every route
  of both servers.

## Consequences

- An SSH tunnel to a loopback agent works as before, because the client
  connects to `127.0.0.1` or `localhost`. Another name for loopback, such
  as one added to `/etc/hosts`, no longer does.
- A request without either header is answered: it does not come from a
  browser.
- A local user can still read a loopback agent, as before.
