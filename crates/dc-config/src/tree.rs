// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Raymond Chiu

//! Lists whose items can be menus holding more items (toolbar, favorite
//! tabs): lookups and edits by path.

/// Where an item sits: indexes from the top list down through menus.
pub type ItemPath = Vec<usize>;

/// An item that may hold more items.
pub trait TreeItem: Sized {
    /// The items of a menu; `None` for anything else.
    fn children(&self) -> Option<&Vec<Self>>;
    /// The items of a menu, to change them.
    fn children_mut(&mut self) -> Option<&mut Vec<Self>>;
}

/// The item at `path` in `items`.
pub fn get<'a, T: TreeItem>(items: &'a [T], path: &[usize]) -> Option<&'a T> {
    let (&first, rest) = path.split_first()?;
    let item = items.get(first)?;
    if rest.is_empty() {
        Some(item)
    } else {
        get(item.children()?, rest)
    }
}

/// The item at `path`, to change it.
pub fn get_mut<'a, T: TreeItem>(items: &'a mut [T], path: &[usize]) -> Option<&'a mut T> {
    let (&first, rest) = path.split_first()?;
    let item = items.get_mut(first)?;
    if rest.is_empty() {
        Some(item)
    } else {
        get_mut(item.children_mut()?, rest)
    }
}

/// The list holding the item at `path`.
pub fn siblings_mut<'a, T: TreeItem>(
    items: &'a mut Vec<T>,
    path: &[usize],
) -> Option<&'a mut Vec<T>> {
    let (_, parent) = path.split_last()?;
    if parent.is_empty() {
        Some(items)
    } else {
        get_mut(items, parent)?.children_mut()
    }
}

/// Every item with its path, menus followed by their items.
pub fn flatten<T: TreeItem>(items: &[T]) -> Vec<(ItemPath, &T)> {
    fn walk<'a, T: TreeItem>(
        items: &'a [T],
        prefix: &mut ItemPath,
        out: &mut Vec<(ItemPath, &'a T)>,
    ) {
        for (i, item) in items.iter().enumerate() {
            prefix.push(i);
            out.push((prefix.clone(), item));
            if let Some(children) = item.children() {
                walk(children, prefix, out);
            }
            prefix.pop();
        }
    }
    let mut out = Vec::new();
    walk(items, &mut Vec::new(), &mut out);
    out
}

/// Inserts `item` at `path` (clamped to the end of its list); `false` when
/// the parent is not a menu.
pub fn insert<T: TreeItem>(items: &mut Vec<T>, path: &[usize], item: T) -> bool {
    let Some(&index) = path.last() else {
        return false;
    };
    match siblings_mut(items, path) {
        Some(list) => {
            list.insert(index.min(list.len()), item);
            true
        }
        None => false,
    }
}

/// Removes the item at `path`.
pub fn remove<T: TreeItem>(items: &mut Vec<T>, path: &[usize]) -> Option<T> {
    let index = *path.last()?;
    let list = siblings_mut(items, path)?;
    (index < list.len()).then(|| list.remove(index))
}

/// Moves the item at `path` one place up or down among its siblings; gives
/// its new path.
pub fn move_item<T: TreeItem>(items: &mut Vec<T>, path: &[usize], up: bool) -> Option<ItemPath> {
    let index = *path.last()?;
    let list = siblings_mut(items, path)?;
    let other = if up {
        index.checked_sub(1)?
    } else {
        Some(index + 1).filter(|&i| i < list.len())?
    };
    list.swap(index, other);
    let mut new = path.to_vec();
    *new.last_mut()? = other;
    Some(new)
}
