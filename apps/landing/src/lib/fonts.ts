import { globalCss } from '@devup-ui/react'

/** The weights `devup.json` uses. */
export const PRETENDARD_WEIGHTS = [
  { name: 'Regular', fontWeight: 400 },
  { name: 'Medium', fontWeight: 500 },
  { name: 'SemiBold', fontWeight: 600 },
  { name: 'Bold', fontWeight: 700 },
  { name: 'ExtraBold', fontWeight: 800 },
]

/**
 * Pretendard's "dynamic subset" cuts each weight into 92 files of 10 to 20 KB;
 * a whole weight is 0.8 MB. The browser loads only the files whose
 * `unicode-range` holds a character of the page. These are the files, by their
 * number in the release's `pretendard-dynamic-subset.css`, with the characters
 * this site uses: `fonts.test.tsx` fails for a character that is in none.
 */
export const PRETENDARD_FILES = [
  {
    file: 91,
    unicodeRange:
      'U+20-22,U+27-2A,U+2C-3B,U+3F,U+41-5D,U+61-7B,U+7D,U+A0,U+B7,U+2013-2014,U+201C-201D',
  },
  { file: 90, unicodeRange: 'U+BB38,U+C758,U+C81C' },
  { file: 89, unicodeRange: 'U+7C,U+CD9C' },
  { file: 88, unicodeRange: 'U+26,U+2B,U+3E,U+40,U+7E,U+BC0F' },
  { file: 87, unicodeRange: 'U+23,U+25,U+5F,U+A9,U+ACAC' },
  { file: 86, unicodeRange: 'U+3C-3D,U+2026' },
  { file: 85, unicodeRange: 'U+5E' },
  { file: 82, unicodeRange: 'U+D7,U+2192' },
  { file: 81, unicodeRange: 'U+24,U+60' },
  { file: 72, unicodeRange: 'U+2194' },
  { file: 71, unicodeRange: 'U+3BC,U+2018-2019' },
  { file: 70, unicodeRange: 'U+2248,U+2264-2265' },
]

const pretendardUrl = (name: string, file: number) =>
  `https://cdn.jsdelivr.net/gh/orioncactus/pretendard@v1.3.9/packages/pretendard/dist/web/static/woff2-dynamic-subset/Pretendard-${name}.subset.${file}.woff2`

globalCss({
  fontFaces: PRETENDARD_WEIGHTS.flatMap(({ name, fontWeight }) =>
    PRETENDARD_FILES.map(({ file, unicodeRange }) => ({
      fontFamily: 'Pretendard',
      src: `url(${pretendardUrl(name, file)}) format("woff2")`,
      fontWeight,
      fontStyle: 'normal',
      fontDisplay: 'swap',
      unicodeRange,
    })),
  ),
})

globalCss({
  fontFaces: [
    {
      fontFamily: 'D2Coding',
      src: 'url(https://cdn.jsdelivr.net/npm/d2coding@1.3.2/fonts/d2coding-full.woff2) format("woff2")',
      fontWeight: 400,
      fontDisplay: 'swap',
    },
  ],
})

/**
 * Letters, digits and punctuation of the weights every page shows above the
 * fold. Without a preload the browser only finds them in the style sheet.
 */
export const PRELOADED_FONTS = ['Regular', 'Medium', 'SemiBold', 'Bold'].map(
  (name) => pretendardUrl(name, 91),
)
