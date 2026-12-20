// Thin wrappers that give React Aria Components the viewer's look (see styles.css).
import type { Key, ReactNode } from 'react'
import {
  Button,
  Input,
  Label,
  ListBox,
  ListBoxItem,
  NumberField,
  Popover,
  Select,
  SelectValue,
  Switch,
  TextArea,
  TextField,
  ToggleButton,
  ToggleButtonGroup,
} from 'react-aria-components'

import { Icon, PATHS } from './icons'

export function Picker({ label, value, options, onChange, compact, className = '' }: {
  label: string
  value: string | null
  options: string[]
  onChange: (v: string) => void
  /** Hide the visible label (it stays the accessible name). */
  compact?: boolean
  className?: string
}) {
  return (
    <Select className={`field picker ${className}`} value={value} onChange={(k: Key | null) => k !== null && onChange(String(k))} aria-label={label}>
      {!compact && <Label>{label}</Label>}
      <Button className="picker-button">
        <SelectValue />
        <span className="chev"><Icon d={PATHS.chevron} size={12} width={2.5} /></span>
      </Button>
      <Popover className="popover">
        <ListBox className="menu">
          {options.map((o) => (
            <ListBoxItem key={o} id={o} className="menu-item">{o}</ListBoxItem>
          ))}
        </ListBox>
      </Popover>
    </Select>
  )
}

export function Segmented<T extends string>({ label, value, options, onChange, className = '' }: {
  label: string
  value: T
  options: { id: T; label: ReactNode }[]
  onChange: (v: T) => void
  className?: string
}) {
  return (
    <ToggleButtonGroup
      className={`segmented ${className}`}
      aria-label={label}
      selectionMode="single"
      disallowEmptySelection
      selectedKeys={[value]}
      onSelectionChange={(keys) => {
        const [k] = [...keys]
        if (k !== undefined) onChange(k as T)
      }}
    >
      {options.map((o) => (
        <ToggleButton key={o.id} id={o.id} className="segment">{o.label}</ToggleButton>
      ))}
    </ToggleButtonGroup>
  )
}

export function Toggle({ children, isSelected, onChange }: { children: ReactNode; isSelected: boolean; onChange: (v: boolean) => void }) {
  return (
    <Switch className="switch" isSelected={isSelected} onChange={onChange}>
      <span className="track" aria-hidden="true"><span className="thumb" /></span>
      {children}
    </Switch>
  )
}

export function Num({ label, value, onChange, unit }: { label: string; value: number; onChange: (v: number) => void; unit?: string }) {
  return (
    <NumberField className="field" value={value} minValue={1} onChange={(v) => Number.isFinite(v) && onChange(v)}>
      <Label>{label}</Label>
      <span className="with-unit"><Input className="input" />{unit && <span className="unit">{unit}</span>}</span>
    </NumberField>
  )
}

export function Text({ label, value, onChange, placeholder, multiline, hideLabel }: {
  label: string
  value: string
  onChange: (v: string) => void
  placeholder?: string
  multiline?: boolean
  hideLabel?: boolean
}) {
  return (
    <TextField className="field" value={value} onChange={onChange} aria-label={hideLabel ? label : undefined}>
      {!hideLabel && <Label>{label}</Label>}
      {multiline ? <TextArea className="input textarea" placeholder={placeholder} /> : <Input className="input" placeholder={placeholder} />}
    </TextField>
  )
}

export { Button }
