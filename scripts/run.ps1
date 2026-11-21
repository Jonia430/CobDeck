# Convenience wrapper: build and launch CobDeck.
#
#   .\scripts\run.ps1              # default (alacritty) kernel
#   .\scripts\run.ps1 -Ghostty     # experimental libghostty-vt kernel
param([switch]$Release, [switch]$Ghostty)
& (Join-Path $PSScriptRoot 'build.ps1') -Run -Release:$Release -Ghostty:$Ghostty
