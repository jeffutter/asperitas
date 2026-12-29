Labelled root found, window starting 50 ms into the clip:

| Clips | dev | holdout |
|---|--:|--:|
| **root played** | 21 of 22 | 14 of 15 |
| root in the bass | 19 of 20 | 10 of 11 |
| inverted | 2 of 2 | 4 of 4 |
| maj | 8 of 8 | 3 of 3 |
| min | 4 of 4 | 2 of 2 |
| 5 | 3 of 3 | 3 of 3 |
| 7 | 2 of 2 | 2 of 2 |
| min7 | 1 of 2 | 2 of 2 |
| maj7 | 1 of 1 | 1 of 2 |
| hdim7 | 2 of 2 | 1 of 1 |
| rootless | 0 of 3 | 0 of 3 |

Root-played clips by where the window starts:

| Window start | dev | holdout |
|---|--:|--:|
| 0 ms | 21 of 22 | 15 of 15 |
| 50 ms | 21 of 22 | 14 of 15 |
| 200 ms | 22 of 22 | 7 of 15 |
| 400 ms | 19 of 22 | 6 of 15 |

Root-played clips missed at the other starts. Level is the window's RMS, and the change is from the 50 ms window:

| Window start | Clip | Split | Label | Heard | Confidence | Level dBFS | Change dB |
|--:|---|---|---|---|--:|--:|--:|
| 0 ms | 19_Ds_min7_p03 | dev | D# min7 | none | 0.00 | -28 | +2 |
| 200 ms | 04_C_maj_p00 | holdout | C maj | G# maj | 0.52 | -60 | -27 |
| 200 ms | 05_Cs_maj_p05 | holdout | C# maj | E maj | 0.43 | -41 | -9 |
| 200 ms | 10_As_min_p05 | holdout | A# min | A hdim7 | 0.10 | -28 | -5 |
| 200 ms | 17_Gs_7_p05 | holdout | G# 7 | A hdim7 | 0.14 | -28 | -5 |
| 200 ms | 18_G_7_p05 | holdout | G 7 | A maj7 | 0.38 | -36 | -12 |
| 200 ms | 22_F_min7_p05 | holdout | F min7 | E min7 | 0.18 | -30 | -7 |
| 200 ms | 24_Cs_maj7_p05 | holdout | C# maj7 | E min | 0.50 | -36 | -10 |
| 200 ms | 27_F_hdim7_p05 | holdout | F hdim7 | B note | 0.91 | -36 | -13 |
| 400 ms | 04_C_maj_p00 | holdout | C maj | G note | 0.74 | -60 | -27 |
| 400 ms | 05_Cs_maj_p05 | holdout | C# maj | E 7 | 0.46 | -52 | -21 |
| 400 ms | 07_Ds_min_p02 | dev | D# min | F# 7 | 0.07 | -21 | -4 |
| 400 ms | 10_As_min_p05 | holdout | A# min | E note | 0.43 | -48 | -25 |
| 400 ms | 11_Gs_5_p02 | dev | G# 5 | A maj7 | 0.38 | -30 | -13 |
| 400 ms | 15_Ds_5_p01 | holdout | D# 5 | A# min7 | 0.46 | -34 | +0 |
| 400 ms | 17_Gs_7_p05 | holdout | G# 7 | none | 0.03 | -39 | -16 |
| 400 ms | 18_G_7_p05 | holdout | G 7 | A maj7 | 0.63 | -47 | -23 |
| 400 ms | 20_Fs_min7_p03 | dev | F# min7 | G# note | 0.68 | -38 | -17 |
| 400 ms | 22_F_min7_p05 | holdout | F min7 | none | 0.05 | -48 | -26 |
| 400 ms | 24_Cs_maj7_p05 | holdout | C# maj7 | none | 0.05 | -58 | -32 |
| 400 ms | 27_F_hdim7_p05 | holdout | F hdim7 | B note | 1.00 | -44 | -21 |

Every clip, window starting 50 ms in:

| Clip | Split | Label | Bass | Heard | Bass heard | Confidence | Root |
|---|---|---|---|---|---|--:|---|
| 01_Gs_maj_p02 | dev | G# maj | G# | G# 5 | G# | 0.93 | ok |
| 02_Cs_maj_p03 | dev | C# maj | C# | C# 5 | C# | 0.97 | ok |
| 03_C_maj_p02 | dev | C maj | C | C 5 | C | 0.34 | ok |
| 04_C_maj_p00 | holdout | C maj | C | C maj | G | 0.67 | ok |
| 05_Cs_maj_p05 | holdout | C# maj | F | C# maj | F | 0.69 | ok |
| 06_D_maj_p01 | holdout | D maj | D | D maj | D | 0.91 | ok |
| 07_Ds_min_p02 | dev | D# min | D# | D# 5 | D# | 0.94 | ok |
| 08_F_min_p02 | dev | F min | C | F min | F | 0.98 | ok |
| 09_D_min_p05 | holdout | D min | D | D 5 | D | 0.98 | ok |
| 10_As_min_p05 | holdout | A# min | A# | A# min7 | A# | 0.90 | ok |
| 11_Gs_5_p02 | dev | G# 5 | G# | G# note | G# | 0.95 | ok |
| 12_F_5_p03 | dev | F 5 | C | F min | C | 0.69 | ok |
| 13_F_5_p05 | holdout | F 5 | F | F min | F | 0.94 | ok |
| 14_B_5_p00 | holdout | B 5 | B | B 5 | G# | 0.49 | ok |
| 15_Ds_5_p01 | holdout | D# 5 | D# | D# 5 | D# | 0.98 | ok |
| 16_Gs_7_p04 | dev | G# 7 | G# | G# 7 | F# | 0.89 | ok |
| 17_Gs_7_p05 | holdout | G# 7 | F# | G# 7 | F# | 0.92 | ok |
| 18_G_7_p05 | holdout | G 7 | G | G 7 | D | 0.47 | ok |
| 19_Ds_min7_p03 | dev | D# min7 | D# | D# min7 | G# | 0.33 | ok |
| 20_Fs_min7_p03 | dev | F# min7 | F# | none | F# | 0.03 | **miss** |
| 21_C_min7_p00 | holdout | C min7 | G | C min7 | A# | 0.79 | ok |
| 22_F_min7_p05 | holdout | F min7 | F | F min7 | F | 0.59 | ok |
| 23_Cs_maj7_p03 | dev | C# maj7 | C# | C# maj7 | G# | 0.89 | ok |
| 24_Cs_maj7_p05 | holdout | C# maj7 | C# | F min | G# | 0.09 | **miss** |
| 25_Fs_maj7_p05 | holdout | F# maj7 | C# | F# min | A | 0.39 | ok |
| 26_Gs_hdim7_p03 | dev | G# hdim7 | G# | G# note | G# | 0.79 | ok |
| 27_F_hdim7_p05 | holdout | F hdim7 | F | F hdim7 | B | 0.36 | ok |
| 28_As_min7_rootless_p03 | dev | A# min7 | G# | none | G# | 0.01 | miss (rootless) |
| 29_C_hdim7_rootless_p04 | dev | C hdim7 | F | F min7 | F | 0.52 | miss (rootless) |
| 30_B_7_rootless_p03 | dev | B 7 | A | G# 5 | A | 0.07 | miss (rootless) |
| 31_B_7_rootless_p00 | holdout | B 7 | A | G# 5 | G# | 0.19 | miss (rootless) |
| 32_G_min7_rootless_p05 | holdout | G min7 | F | A# maj | F | 0.42 | miss (rootless) |
| 33_Fs_maj7_rootless_p05 | holdout | F# maj7 | F | A# min7 | F | 0.51 | miss (rootless) |
| 34_E_maj_synthetic | dev | E maj | E | E 5 | E | 0.74 | ok |
| 35_A_maj_synthetic | dev | A maj | A | A maj | A | 0.91 | ok |
| 36_D_maj_synthetic | dev | D maj | D | D maj | D | 0.82 | ok |
| 37_G_maj_synthetic | dev | G maj | G | G maj | G | 0.72 | ok |
| 38_C_maj_synthetic | dev | C maj | C | C maj | C | 0.83 | ok |
| 39_E_min_synthetic | dev | E min | E | E 5 | E | 0.95 | ok |
| 40_A_min_synthetic | dev | A min | A | A min | A | 0.71 | ok |
| 41_E_5_synthetic | dev | E 5 | E | E 5 | E | 0.96 | ok |
| 42_E_7_synthetic | dev | E 7 | E | E 7 | E | 0.66 | ok |
| 43_B_hdim7_synthetic | dev | B hdim7 | B | B hdim7 | B | 0.84 | ok |
