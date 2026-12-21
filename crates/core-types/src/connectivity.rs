/// Computes Strongly Connected Components (iterative Tarjan's algorithm) on directed CAR edges.
/// Returns `(component_id_per_node, component_sizes)`.
pub fn compute_car_sccs(num_nodes: usize, adj: &[Vec<usize>]) -> (Vec<u32>, Vec<usize>) {
    let mut index_counter = 0u32;
    let mut indices = vec![u32::MAX; num_nodes];
    let mut lowlink = vec![0u32; num_nodes];
    let mut on_stack = vec![false; num_nodes];
    let mut tarjan_stack: Vec<usize> = Vec::new();
    let mut comp_id = vec![u32::MAX; num_nodes];
    let mut comp_sizes: Vec<usize> = Vec::new();

    // Iterative DFS stack: (node, next_neighbor_idx)
    let mut call_stack: Vec<(usize, usize)> = Vec::new();

    for start in 0..num_nodes {
        if indices[start] != u32::MAX {
            continue;
        }
        indices[start] = index_counter;
        lowlink[start] = index_counter;
        index_counter += 1;
        tarjan_stack.push(start);
        on_stack[start] = true;
        call_stack.push((start, 0));

        while let Some((u, next_i)) = call_stack.last_mut() {
            let u = *u;
            if *next_i < adj[u].len() {
                let v = adj[u][*next_i];
                *next_i += 1;
                if indices[v] == u32::MAX {
                    indices[v] = index_counter;
                    lowlink[v] = index_counter;
                    index_counter += 1;
                    tarjan_stack.push(v);
                    on_stack[v] = true;
                    call_stack.push((v, 0));
                } else if on_stack[v] {
                    lowlink[u] = lowlink[u].min(indices[v]);
                }
            } else {
                call_stack.pop();
                if let Some(&(parent, _)) = call_stack.last() {
                    lowlink[parent] = lowlink[parent].min(lowlink[u]);
                }
                if lowlink[u] == indices[u] {
                    let cid = comp_sizes.len() as u32;
                    let mut size = 0usize;
                    while let Some(w) = tarjan_stack.pop() {
                        on_stack[w] = false;
                        comp_id[w] = cid;
                        size += 1;
                        if w == u {
                            break;
                        }
                    }
                    comp_sizes.push(size);
                }
            }
        }
    }

    (comp_id, comp_sizes)
}

