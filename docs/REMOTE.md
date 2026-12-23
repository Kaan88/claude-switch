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
   without an address nothing is served.
4. Turn on **Phone view**, open your public HTTPS hostname on the phone, and sign in with Access.
   Turn off **Phone view** to release the port. It is one setting for all Switch windows: one of
   them serves the phone, with its own tabs, and another takes over when that one closes.

The phone shows conversation text, reasoning, tools and their results, and pending cards.
Use **Earlier** to load more history. Answer questions and approve tools on the PC.

The keys a tab uses itself (its endpoint's, also replaced ones, and its search key) are hidden on
the phone. Any other key or password that a tool prints is shown, as it is on the PC.
