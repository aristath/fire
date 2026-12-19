# Project Guidelines

## Fund and investment approach

- This app manages a retirement fund with a 15-year horizon, not a conventional 30+ year retirement fund.
- Do not default to "boring, steady growth" strategies.
- Follow the approach of buying cheap and selling high.
- Avoid selling; usually sell only to fund other purchases.

## Code and architecture

- Use the IBKR API for broker integration.
- Keep the codebase clean and lean. If something is unused, it should not exist.
- Inline comments are forbidden in code. Do not use them to document or justify workarounds or suboptimal solutions.
- Always implement the optimal solution. No hacks, patches, or workarounds; address root causes with architecturally sound solutions.
- Prefer the smallest correct implementation. If 10 lines can do the job instead of 50, use 10 lines.
- Be strategic and deliberate.

## Communication and documentation

- Do not make assumptions. If in doubt, ask the user.
- Keep documentation always up to date.
