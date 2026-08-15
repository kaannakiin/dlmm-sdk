use crate::*;
use std::collections::HashMap;

pub trait BinArraySource {
    fn bin_array(&self, index: i32) -> Option<&BinArray>;
}

impl BinArraySource for HashMap<i32, BinArray> {
    fn bin_array(&self, index: i32) -> Option<&BinArray> {
        self.get(&index)
    }
}
