// Ported from `std::nth_element` of libc++ (LLVM 17), Copyright the LLVM
// Project's contributors.
// SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception

//! Hoare's selection: puts the element that belongs at `nth` there, what is
//! smaller before it and what is larger behind it. Rust's own selection leaves
//! equal elements in an order that is not promised from one version to the
//! next. The pieces of symmetric meshes hang on that order, so it is fixed here.

pub fn nth_element<T: Copy>(all: &mut [T], nth: usize, key: impl Fn(&T) -> f32) {
    let less = |all: &[T], i: usize, j: usize| key(&all[i]) < key(&all[j]);
    // Sorts three; whether that moved any.
    let sort3 = |all: &mut [T], x: usize, y: usize, z: usize| {
        if !less(all, y, x) {
            if !less(all, z, y) {
                return false;
            }
            all.swap(y, z);
            if less(all, y, x) {
                all.swap(x, y);
            }
        } else if less(all, z, y) {
            all.swap(x, z);
        } else {
            all.swap(x, y);
            if less(all, z, y) {
                all.swap(y, z);
            }
        }
        true
    };
    let (mut first, mut last) = (0, all.len());
    'narrow: while nth != last {
        match last - first {
            0 | 1 => return,
            2 => {
                if less(all, last - 1, first) {
                    all.swap(first, last - 1);
                }
                return;
            }
            3 => {
                sort3(all, first, first + 1, last - 1);
                return;
            }
            4..=7 => {
                for i in first..last - 1 {
                    let least = (i + 1..last).fold(i, |least, j| if less(all, j, least) { j } else { least });
                    all.swap(i, least);
                }
                return;
            }
            _ => {}
        }
        let mut middle = first + (last - first) / 2;
        let mut moved = sort3(all, first, middle, last - 1);
        let (mut i, mut j) = (first, last - 1);
        if !less(all, i, middle) {
            // The first is as large as the pivot: look for a smaller one.
            loop {
                j -= 1;
                if i == j {
                    // None: part what is equal to the first from what is larger.
                    i += 1;
                    j = last - 1;
                    if !less(all, first, j) {
                        loop {
                            if i == j {
                                return;
                            }
                            if less(all, first, i) {
                                all.swap(i, j);
                                i += 1;
                                break;
                            }
                            i += 1;
                        }
                    }
                    if i == j {
                        return;
                    }
                    loop {
                        while !less(all, first, i) {
                            i += 1;
                        }
                        j -= 1;
                        while less(all, first, j) {
                            j -= 1;
                        }
                        if i >= j {
                            break;
                        }
                        all.swap(i, j);
                        i += 1;
                    }
                    if nth < i {
                        return;
                    }
                    first = i;
                    continue 'narrow;
                }
                if less(all, j, middle) {
                    all.swap(i, j);
                    moved = true;
                    break;
                }
            }
        }
        i += 1;
        if i < j {
            loop {
                while less(all, i, middle) {
                    i += 1;
                }
                j -= 1;
                while !less(all, j, middle) {
                    j -= 1;
                }
                if i >= j {
                    break;
                }
                all.swap(i, j);
                moved = true;
                if middle == i {
                    middle = j;
                }
                i += 1;
            }
        }
        if i != middle && less(all, middle, i) {
            all.swap(i, middle);
            moved = true;
        }
        if nth == i {
            return;
        }
        let side = if nth < i { first..i } else { i..last };
        if !moved && (side.start + 1..side.end).all(|j| !less(all, j, j - 1)) {
            return;
        }
        if nth < i {
            last = i;
        } else {
            first = i + 1;
        }
    }
}
