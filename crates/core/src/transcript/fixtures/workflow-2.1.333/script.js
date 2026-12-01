export const meta = {
  name: 'fixture-review',
  description: 'Review the change, then verify each finding (the skeptic\'s round)',
  phases: [{ title: 'Triage', detail: 'one agent per area', model: 'sonnet' }, { title: 'Fix' }, { title: 'Verify', detail: 'a skeptic re-checks' },],
}
const CTX = `not read ${process.env.HOME}`
phase('Triage')
