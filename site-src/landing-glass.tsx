import { createElement, Fragment, useLayoutEffect, type ReactNode } from 'react'
import { createPortal, flushSync } from 'react-dom'
import { createRoot } from 'react-dom/client'
import { GlassButton } from './vendor/liquid-glass/glass-button'
import { GlassCard } from './vendor/liquid-glass/glass-card'
import { GlassLayer } from './vendor/liquid-glass/glass-layer'

const names: Record<string, string> = {
  class: 'className',
  'stroke-width': 'strokeWidth',
  'stroke-linecap': 'strokeLinecap',
  'stroke-linejoin': 'strokeLinejoin',
  'fill-rule': 'fillRule',
  'clip-rule': 'clipRule',
}

function attributes(element: Element): Record<string, string> {
  return Object.fromEntries(
    Array.from(element.attributes, ({ name, value }) => [names[name] ?? name, value]),
  )
}

function contents(element: Element): ReactNode[] {
  return Array.from(element.childNodes, (node, key) =>
    node instanceof Element
      ? createElement(node.localName, { ...attributes(node), key }, ...contents(node))
      : node.nodeType === Node.TEXT_NODE ? node.textContent : null,
  )
}

function action(element: Element) {
  const { className = '', ...attrs } = attributes(element)
  const children = contents(element)
  const material = element.classList.contains('btn-primary') ? 'tinted' : 'clear'
  return element.localName === 'a' ? (
    <GlassButton material={material} pull={false} asChild>
      <a {...attrs} className={className}>{children}</a>
    </GlassButton>
  ) : (
    <GlassButton {...attrs} className={className} pull={false}>
      {children}
    </GlassButton>
  )
}

const cardOptics = {
  dark: { tintColor: '#111621', borderAlpha: 0.22 },
}

function card(element: Element) {
  const { className = '', ...attrs } = attributes(element)
  return (
    <GlassCard {...attrs} className={className} role={element.localName === 'article' ? 'article' : undefined}
      tint={0.65} blur={5} optics={cardOptics}>
      {contents(element)}
    </GlassCard>
  )
}

function Panel({ host }: { host: HTMLElement }) {
  useLayoutEffect(() => {
    const canvas = host.querySelector(':scope > canvas')
    if (canvas) host.prepend(canvas)
  }, [host])
  return (
    <GlassLayer tint={0.72} blur={7} swell={false} optics={{
      bendMode: 'radial',
      dark: { tintColor: '#111621', borderColor: '#ffffff', borderAlpha: 0.23 },
    }} />
  )
}

const islands: { original: HTMLElement; slot: HTMLElement; view: ReactNode }[] = []
for (const group of document.querySelectorAll<HTMLElement>('.hero-actions, .site-nav, .bento, .try-grid')) {
  const view = group.matches('.bento, .try-grid') ? card : action
  islands.push({
    original: group,
    slot: group.cloneNode(false) as HTMLElement,
    view: Array.from(group.children, (element, key) =>
      createElement(Fragment, { key }, view(element)),
    ),
  })
}
for (const button of document.querySelectorAll<HTMLElement>('.nav-toggle, .copy-btn')) {
  const slot = document.createElement('div')
  slot.className = 'glass-island-child'
  islands.push({ original: button, slot, view: action(button) })
}

const layers = Array.from(
  document.querySelectorAll<HTMLElement>('.announce, .console, .doc-card, .cta, .window, .terminal'),
)
const mount = document.createElement('div')
mount.hidden = true
document.body.append(mount)
const root = createRoot(mount)
for (const host of layers) host.setAttribute('data-glass-host', '')

flushSync(() => root.render([
  ...islands.map(({ view, slot }, key) => createPortal(view, slot, `island-${key}`)),
  ...layers.map((host, key) => createPortal(<Panel host={host} />, host, `layer-${key}`)),
]))

for (const { original, slot } of islands) {
  if (slot.firstElementChild) original.replaceWith(slot)
}
