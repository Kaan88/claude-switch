# Remote phone view

Switch can show its open native tabs and their parent conversations in a phone browser.
Keep Switch running and the PC awake while you use it.

1. In Cloudflare, publish a hostname through a tunnel served by this PC. Set the origin to
   `http://127.0.0.1:47615`, or use the local port you choose in Switch. The origin Host header
   must be the same as the public hostname. Leave the host override empty if it already matches.
2. Protect that hostname with a Cloudflare Access self-hosted application. Give yourself an
   **Allow** policy. An IP-based Allow policy is fine. A **Bypass** policy omits the
   `Cf-Access-Jwt-Assertion` header, so Switch returns 403. Use Access for every path on the
   hostname, including the scripts and live stream.
3. In **Settings › Remote**, enter the **Local port** (default **47615**), **Hostname**
   (the public DNS name without a scheme), **Team domain** (such as
   `my-team.cloudflareaccess.com`), and **App AUD** (the application's Audience tag).
4. Turn on **Phone view**, open your public HTTPS hostname on the phone, and sign in with Access.
   Turn off **Phone view** to release the port.

The phone shows conversation text, reasoning, tools and their results, and pending cards.
Use **Earlier** to load more history. Answer questions and approve tools on the PC.
