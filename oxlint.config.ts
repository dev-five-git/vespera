import config from 'eslint-plugin-devup/oxlint-config'

// `devup/ui/no-unknown-style-spread` (new in @devup-ui/eslint-plugin 1.1) is a
// type-aware rule: it calls `getParserServices`, which oxlint's JS plugins do
// not provide, so it throws on every file. eslint-plugin-devup's oxlint config
// enables every devup-ui rule, so switch this one off until it runs under oxlint.
export default {
  ...config,
  rules: {
    ...config.rules,
    'devup/ui/no-unknown-style-spread': 'off',
  },
}
