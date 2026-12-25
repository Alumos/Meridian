import { useLayoutEffect, useRef, useState } from 'react'
import { thumbHashToDataURL } from '../lib/thumbhash'

export interface ThumbHashImageProps {
  src: string
  alt: string
  thumbhash?: string | null
  className?: string
  wrapperClassName?: string
  loading?: 'lazy' | 'eager'
  decoding?: 'async' | 'sync' | 'auto'
}

/**
 * Renders an instant ThumbHash placeholder on frame 0 and cross-fades the high-res image
 * on load without flickering already browser-cached images.
 */
export function ThumbHashImage({
  src,
  alt,
  thumbhash,
  className = 'h-full w-full object-cover',
  wrapperClassName = 'block h-full w-full',
  loading,
  decoding = 'async',
}: ThumbHashImageProps) {
  const placeholderUrl = thumbHashToDataURL(thumbhash)
  const imgRef = useRef<HTMLImageElement | null>(null)
  const [loadedSrc, setLoadedSrc] = useState<string | null>(null)

  useLayoutEffect(() => {
    const el = imgRef.current
    if (el && el.complete && el.naturalWidth > 0) {
      setLoadedSrc(src)
    }
  }, [src])

  const loaded = loadedSrc === src
  const hiddenUntilLoad = Boolean(placeholderUrl) && !loaded

  return (
    <span
      className={wrapperClassName}
      style={
        placeholderUrl
          ? {
              backgroundImage: `url("${placeholderUrl}")`,
              backgroundSize: 'cover',
              backgroundPosition: 'center',
            }
          : undefined
      }
    >
      <img
        ref={imgRef}
        src={src}
        alt={alt}
        loading={loading}
        decoding={decoding}
        onLoad={() => setLoadedSrc(src)}
        className={`${className} transition-[opacity,transform] duration-300 ${hiddenUntilLoad ? 'opacity-0' : 'opacity-100'}`}
      />
    </span>
  )
}
