# Convenience wrapper: build and launch hive-deck.
param([switch]$Release)
& (Join-Path $PSScriptRoot 'build.ps1') -Run -Release:$Release
