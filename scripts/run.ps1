# Convenience wrapper: build and launch CobDeck.
#
#   .\scripts\run.ps1              # default (libghostty-vt) kernel
#   .\scripts\run.ps1 -Alacritty   # old alacritty_terminal kernel
param([switch]$Release, [switch]$Ghostty, [switch]$Alacritty)
& (Join-Path $PSScriptRoot 'build.ps1') -Run -Release:$Release -Ghostty:$Ghostty -Alacritty:$Alacritty
