'use client'

// GlassSelect — a select whose list is one body of liquid glass with its trigger: it swells out
// of the whole button, holds on by a neck that thins and snaps, and closes by the same motion
// played backwards (GlassPopup, `glass-popup.tsx`).
//
//   <GlassSelect label="Role" placeholder="Pick a role" options={[{ value: 'admin', label: 'Admin' }]} />
//
// UI SDK owns the behaviour (keyboard, typeahead, focus, the top layer, positioning, ARIA); the
// kit's engine owns the material. Needs @ui-sdk/core and @ui-sdk/react.
// Without WebGL2 it is a plain frosted list.

import { Select, SelectContent, SelectItem, SelectLabel, SelectList, SelectTrigger, SelectValue } from '@ui-sdk/react/select'
import type { CSSProperties, ReactNode } from 'react'

import type { GlassTempo } from './engine'
import { GlassPopupAnchor, GlassPopupSurface, useGlassPopup } from './glass-popup'

export type GlassSelectOption = { value: string; label: ReactNode; disabled?: boolean }

export type GlassSelectProps = {
  label: ReactNode
  options: GlassSelectOption[]
  value?: string | null
  defaultValue?: string | null
  onValueChange?: (value: string | null) => void
  placeholder?: string
  disabled?: boolean
  name?: string
  /** `quick`: it opens in 250 ms and shuts in 200 (Emil Kowalski's timings for a list that opens), the same motion played faster. Default: the page's tempo (`setGlassTempo`), else `default`, the time it was made with. */
  tempo?: GlassTempo
  className?: string
  /** The surrounding row already shows this caption. The label stays so the trigger keeps its name. */
  labelHidden?: boolean
  /** Names the trigger when `label` is empty. */
  'aria-label'?: string
}

export function GlassSelect({ label, options, value, defaultValue, onValueChange, placeholder, disabled, name, tempo, className = '', labelHidden = false, 'aria-label': ariaLabel }: GlassSelectProps) {
  // w-fit hugs the current label. The open menu is pinned with an inline width:
  // the popup's own stylesheet sets width:auto and would ignore a width class.
  const hug = /(^|\s)!?w-fit(?:\s|$)/.test(className)
  const menuWidth = '10rem'
  const popup = useGlassPopup({ matchWidth: !hug, tempo })
  const controlled = value !== undefined ? { value } : {}
  const initial = defaultValue !== undefined ? { defaultValue } : {}
  // A width utility in className replaces the default, the same way a rounded
  // class replaces the button's pill: stylesheet order would otherwise keep w-64.
  const width = /(^|\s)!?w-/.test(className) ? '' : 'w-64'

  return (
    <Select
      {...controlled}
      {...initial}
      onValueChange={(next: unknown) => onValueChange?.((next as string | null) ?? null)}
      placeholder={placeholder}
      disabled={disabled}
      name={name}
      items={options.map((option) => ({
        value: option.value,
        label: typeof option.label === 'string' ? option.label : option.value,
        disabled: option.disabled,
      }))}
    >
      <div className={['flex', width, 'flex-col gap-2', className].filter(Boolean).join(' ')}>
        {label ? (
          <SelectLabel className={labelHidden ? 'sr-only' : 'text-sm font-medium text-neutral-900 dark:text-white'}>{label}</SelectLabel>
        ) : null}
        <SelectTrigger
          data-glass-host=""
          aria-label={label ? undefined : ariaLabel}
          className={`flex h-9 ${hug ? 'w-max gap-2' : 'w-full'} cursor-pointer items-center justify-between rounded-full border border-black/10 bg-white/60 pr-2.5 pl-3 text-sm font-medium whitespace-nowrap text-neutral-900 outline-none select-none focus-visible:ring-2 focus-visible:ring-[#3291FF] focus-visible:ring-offset-2 disabled:cursor-not-allowed disabled:opacity-40 dark:border-white/15 dark:bg-white/10 dark:text-white data-[glass-tone=dark]:text-white data-[glass-tone=light]:text-neutral-900`}
        >
          <GlassPopupAnchor popup={popup} />
          <SelectValue className={hug ? undefined : 'min-w-0 truncate'} />
          <svg aria-hidden viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" className="size-3.5 shrink-0 opacity-60">
            <path d="m6 9 6 6 6-6" />
          </svg>
        </SelectTrigger>
      </div>
      <SelectContent
        data-glass-popup=""
        data-glass-skip=""
        sideOffset={8}
        style={hug ? { width: menuWidth, minWidth: menuWidth, maxWidth: menuWidth, boxSizing: 'border-box' } : undefined}
        className="rounded-2xl p-1 text-sm text-neutral-900 outline-none data-[glass-tone=dark]:text-white data-[glass-tone=light]:text-neutral-900"
      >
        <GlassPopupSurface popup={popup} />
        <SelectList className="max-h-72 w-full overflow-y-auto rounded-xl outline-none">
          {options.map((o, i) => (
            <SelectItem
              key={o.value}
              value={o.value}
              disabled={o.disabled}
              title={typeof o.label === 'string' ? o.label : undefined}
              style={{ '--glass-i': i } as CSSProperties}
              className="relative flex h-8 w-full min-w-0 cursor-pointer items-center rounded-lg px-3 font-medium outline-none select-none data-[disabled]:cursor-not-allowed data-[disabled]:opacity-40 data-[highlighted]:bg-black/8 data-[selected]:font-semibold dark:data-[highlighted]:bg-white/12"
            >
              <span className="min-w-0 truncate">{o.label}</span>
            </SelectItem>
          ))}
        </SelectList>
      </SelectContent>
    </Select>
  )
}

export default GlassSelect
