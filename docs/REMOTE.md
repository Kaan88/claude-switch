# Remote phone view

Switch can show its open native tabs and their parent conversations in a phone browser.
Keep Switch running and the PC awake while you use it.

1. In Cloudflare, publish a hostname through a tunnel served by this PC. Set the origin to
   `http://127.0.0.1:47615`, or use the local port you choose in Switch. The origin Host header
   must be the same as the public hostname. Leave the host override empty if it already matches.
2. Protect that hostname with a Cloudflare Access self-hosted application. Give yourself an
   **Allow** policy for your own email address, not for an IP address or a whole domain. A
   **Bypass** policy omits the `Cf-Access-Jwt-Assertion` header, so Switch returns 403. Use
   Access for every path on the hostname, including the scripts and live stream.
3. In **Settings › Remote**, enter the **Local port** (default **47615**), **Hostname**
   (the public DNS name without a scheme), **Team domain** (such as
   `my-team.cloudflareaccess.com`), **App AUD** (the application's Audience tag), and **Your
   email** (the address you sign in to Access with; separate several with commas). Switch checks
   the address itself: anyone else is refused, even if the Access policy lets them in, and
   without an address nothing is served. A changed address is used only when you press Enter in
   the field, because half of one can be somebody else's. If you leave the field, it stays there
   with "Press Enter to use it."; closing Settings in any way, or quitting, drops it. It reads
   once it is saved. If that fails, or another window saved an address meanwhile, the saved one
   stays in use and Switch says so, with what you typed; if you were quitting, the window stays
   open for that, and closes when you close it again. The other fields are used after a short pause.
4. Turn on **Phone view**, open your public HTTPS hostname on the phone, and sign in with Access.
   Turn off **Phone view** to release the port. It is one setting for all Switch windows: one of
   them serves the phone, with its own tabs, and another takes over when that one closes. An
   address you change in another window than that is used within about three seconds: the phone's
   connection ends, and only the new address reads from then on, still with the same tabs. If the phone view stops
   by itself, the switch says why, and Switch starts it again after a few seconds.

The phone shows conversation text, reasoning, tools and their results, and pending cards.
Use **Earlier** to load more history. Answer questions and approve tools on the PC.

After the phone slept, a message that was still being written, a running tool, a notice or a card
that changed meanwhile is not left on the page as it was. If it is not among the newest messages,
the page starts after it, and **Earlier** loads it again with what came before. When another window
undid a prompt and went on with the same chat, the page loads the chat anew.

When your sign-in ends, the page clears itself and asks you to sign in again, also when the phone
has no connection or slept meanwhile. How long a sign-in lasts is the session duration of the
Access application.

Programs on the PC can connect to the local port, but without your sign-in they get nothing. A new
connection has about two and a half seconds to send its first request, and when all 32 are in use
the oldest one that never showed a valid sign-in makes room for the next.

The keys a tab uses itself (its endpoint's, also replaced ones, and its search key) are hidden on
the phone, also where a text was cut inside one. Any other key or password that a tool prints is shown, as it is on the PC.
