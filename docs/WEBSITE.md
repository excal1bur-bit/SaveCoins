# Project website

The static site lives in [`site/`](../site/) and is published at
<https://www.savecoin.eu>. It includes:

- `/` — project overview, chain parameters, endpoints, quick start, live stats
- `/whitepaper/` — HTML rendering of [`docs/WHITEPAPER.md`](WHITEPAPER.md)
- `/whitepaper.md` — the Markdown source for download

## Regenerating the whitepaper page

The HTML is generated from the Markdown source so the two cannot drift:

```bash
python3 -m pip install --user markdown
python3 scripts/build-site.py
```

This writes `site/whitepaper/index.html` and copies the source to
`site/whitepaper.md`.

## Deploying

Files are served from `/var/www/savecoin-site` on the public node host. The
nginx server block is appended to `/etc/nginx/sites-enabled/savecoins` and:

- serves the static root with `try_files`;
- proxies `GET /api/status` to the local node on `127.0.0.1:9500` for the live
  height/difficulty/peers cards;
- serves `/whitepaper.md` as `text/markdown`;
- uses the TLS certificate in `/etc/letsencrypt/live/www.savecoin.eu`.

Example update:

```bash
scp -r site/. root@45.133.9.43:/var/www/savecoin-site/
ssh root@45.133.9.43 'chown -R www-data:www-data /var/www/savecoin-site'
```

## DNS and TLS notes

The working record is:

```text
www.savecoin.eu.  A  45.133.9.43
```

The apex `savecoin.eu.` currently has **no** A/AAAA record, so a CNAME or other
record pointing "to `.`" does not make the bare domain work. If the apex should
also serve the site, add an A record for `savecoin.eu` to the same address and
reissue the certificate:

```bash
/opt/certbot/bin/certbot certonly --standalone --http-01-port 8080 \
  --key-type ecdsa --agree-tos --email dev@savecoins.local --no-eff-email \
  -d savecoin.eu -d www.savecoin.eu
```

Then add `savecoin.eu` to the `server_name` directive and reload nginx. The
existing `certbot-renew.timer` renews all certificates on the host.
