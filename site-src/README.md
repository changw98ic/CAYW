# CAYW website glass components

Cloudflare continues to serve the static files in `site/`. No Node.js process or
build command is needed at deploy time. To regenerate the checked-in glass bundle:

```sh
cd site-src
npm ci
npm run build
```

The source under `vendor/liquid-glass` comes verbatim from
[Liquid Glass UI](https://github.com/bilalgursen/liquid-glass/tree/bd3f6213581817b8f376e4183882c1b5e5683b1c)
(MIT). The build writes `site/liquid-glass.js` and its adjacent third-party license file.
The existing landing-page HTML stays readable without JavaScript. With JavaScript,
`GlassButton` and `GlassCard` replace the relevant controls and cards, and
`GlassLayer` decorates the existing linked cards and panels. The existing site
CSS remains the fallback if the browser cannot draw WebGL2.
