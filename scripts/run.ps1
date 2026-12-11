# Convenience wrapper: build and launch CobDeck.
#
#   .\scripts\run.ps1              # build and launch
param([switch]$Release)
& (Join-Path $PSScriptRoot 'build.ps1') -Run -Release:$Release
