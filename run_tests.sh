#!/bin/bash

exec cargo nextest run --workspace --all-features "$@"
