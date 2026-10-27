# Convenience wrapper: build and launch CobDeck.
param([switch]$Release)
& (Join-Path $PSScriptRoot 'build.ps1') -Run -Release:$Release
