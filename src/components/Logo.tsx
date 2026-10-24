export function Logo({ size = 28, glow = false }: { size?: number; glow?: boolean }) {
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 64 64"
      className={`logo ${glow ? 'logo-glow' : ''}`}
      aria-label="Hive"
    >
      <path d="M32 7 53 19v26L32 57 11 45V19L32 7Z" fill="none" stroke="currentColor" strokeWidth="2.6" />
      <path d="M22 24v16M22 31.5h10M32 24v16" stroke="currentColor" strokeWidth="3" strokeLinecap="round" />
      <circle cx="43" cy="32" r="2.6" fill="currentColor" />
      <path d="M32 7 53 19 32 31 11 19 32 7Z" fill="currentColor" opacity="0.08" />
    </svg>
  );
}
