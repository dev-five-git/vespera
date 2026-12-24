import { globalCss, ThemeScript } from '@devup-ui/react'
import { resetCss } from '@devup-ui/reset-css'
import type { Metadata } from 'next'

import { Footer } from '@/components/footer'
import { Header } from '@/components/header'
import { HeaderProvider } from '@/components/header/header-provider'
import { MobileMenu } from '@/components/mobile-menu'
import { SearchDimmer } from '@/components/search/dimmer'
import {
  SearchContextBoundary,
  SearchProvider,
} from '@/components/search/provider'
import { SearchResult } from '@/components/search/result'
import { SearchSheet } from '@/components/search-sheet'
import {
  SheetRoute,
  SheetRouteBoundary,
  SheetRouter,
} from '@/components/sheet/router'
import { PRELOADED_FONTS } from '@/lib/fonts'

resetCss()

globalCss({
  html: {
    scrollPaddingTop: '68px',
  },
  body: {
    fontFamily: 'Pretendard, system-ui, sans-serif',
  },
  figure: {
    margin: 0,
  },
  code: {
    py: '8px',
    px: '16px',
    fontFamily: 'D2Coding, monospace',
    fontSize: ['13px', '15px'],
    fontStyle: 'normal',
    fontWeight: 700,
    lineHeight: '1.5',
    letterSpacing: '-0.03em',
  },
  pre: {
    borderRadius: '10px',
  },
  'pre,code,figure': {
    overflowX: 'auto',
  },
  // The `pre` is what the keyboard can focus, so it has to be what scrolls.
  'pre>code': {
    boxSizing: 'border-box',
    minW: '100%',
    overflowX: 'visible',
    w: 'max-content',
  },
  a: {
    textDecoration: 'none',
  },
})

export const metadata: Metadata = {
  title: 'Vespera',
  description: 'FastAPI-like DX for Rust/Axum with automated OpenAPI 3.1',
  alternates: {
    canonical: 'https://vespera.devfive.kr',
  },
  metadataBase: new URL('https://vespera.devfive.kr'),
  openGraph: {
    title: 'Vespera',
    description: 'FastAPI-like DX for Rust/Axum with automated OpenAPI 3.1',
    images: ['https://vespera.devfive.kr/og-image.webp'],
    siteName: 'Vespera',
    type: 'website',
    url: 'https://vespera.devfive.kr',
  },
}

export default function RootLayout({
  children,
}: Readonly<{
  children: React.ReactNode
}>) {
  return (
    <html lang="en" suppressHydrationWarning>
      <head>
        {PRELOADED_FONTS.map((href) => (
          <link
            key={href}
            as="font"
            crossOrigin="anonymous"
            href={href}
            rel="preload"
            type="font/woff2"
          />
        ))}
        <ThemeScript auto />
        <meta content="width=device-width, initial-scale=1.0" name="viewport" />
        <link href="/favicon.ico" rel="shortcut icon" />
      </head>
      <body>
        <SearchProvider>
          <SheetRouter>
            <SheetRoute name="mobile-menu">
              <SheetRoute name="search">
                <HeaderProvider>
                  <SearchDimmer />
                  <Header />
                  <MobileMenu />
                  <SearchSheet />
                  <SearchContextBoundary state="value">
                    <SearchContextBoundary state="dimmed">
                      <SearchResult />
                    </SearchContextBoundary>
                    <SearchContextBoundary reverse state="dimmed">
                      <SheetRouteBoundary name="search">
                        <SearchResult />
                      </SheetRouteBoundary>
                    </SearchContextBoundary>
                  </SearchContextBoundary>
                  {children}
                  <Footer />
                </HeaderProvider>
              </SheetRoute>
            </SheetRoute>
          </SheetRouter>
        </SearchProvider>
      </body>
    </html>
  )
}
