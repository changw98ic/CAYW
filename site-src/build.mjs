import { appendFile, readFile } from 'node:fs/promises'
import { build } from 'esbuild'

const outfile = '../site/liquid-glass.js'
await build({
  entryPoints: ['landing-glass.tsx'],
  outfile,
  bundle: true,
  minify: true,
  jsx: 'automatic',
  format: 'iife',
  target: ['safari16', 'chrome105', 'firefox115'],
  define: { 'process.env.NODE_ENV': '"production"' },
  legalComments: 'linked',
})

const licenses = [
  ['Liquid Glass UI · https://github.com/bilalgursen/liquid-glass/tree/bd3f6213581817b8f376e4183882c1b5e5683b1c', 'vendor/liquid-glass/LICENSE'],
  ['React, React DOM and Scheduler · https://github.com/facebook/react', 'node_modules/react/LICENSE'],
  ['UI SDK Core and React · https://github.com/vercel-labs/ui', 'node_modules/@ui-sdk/core/LICENSE'],
]
const notices = await Promise.all(licenses.map(async ([name, path]) => (
  `${name}\n\n${(await readFile(path, 'utf8')).trim()}\n`
)))
await appendFile(`${outfile}.LEGAL.txt`, `\n${notices.join('\n')}`)
