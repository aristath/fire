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
- The code should be readable and understandable by humnas.
- The code should be self-explanatory. Prefer verbose names for variables, constants etc.
- If the code is not self-explanatory, if a reader won't be able to understand it at a glance, then the code is bad and needs to be refactored.
- This project is hosted locally, on a device that is not accessible from the web. Security is not a concern.

## Communication and documentation

- Do not make assumptions. If in doubt, ask the user.
- Keep documentation always up to date.
