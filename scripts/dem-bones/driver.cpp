// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//
// Test-only driver for EA's dem-bones (BSD-3-Clause, fetched by run.sh, not
// shipped with Unrealizer). Reads an animated mesh dumped by the
// `bench_dem_bones_reference` test, solves bones + skin weights with
// dem-bones, and prints the reconstruction error so the test can score
// Unrealizer's own SSDR solver against it.
//
// Input (text): "uzdb 1", then "nV nF nB nnz iters", nV rest positions,
// nF*nV frame positions (frame-major), "nT", nT triangles.
// Output: "rmse <v>", "mean <v>", "p95 <v>", "max <v>" in input units.

#include <DemBones/DemBones.h>

#include <algorithm>
#include <cmath>
#include <fstream>
#include <iostream>
#include <string>
#include <vector>

int main(int argc, char** argv) {
    if (argc < 2) {
        std::cerr << "usage: dem-bones-driver <dump.txt>\n";
        return 2;
    }
    std::ifstream in(argv[1]);
    std::string magic;
    int version = 0;
    in >> magic >> version;
    if (magic != "uzdb" || version != 1) {
        std::cerr << "not a uzdb 1 dump\n";
        return 2;
    }
    int nV, nF, nB, nnz, iters;
    in >> nV >> nF >> nB >> nnz >> iters;

    Dem::DemBones<double, float> db;
    db.nV = nV;
    db.nF = nF;
    db.nS = 1;
    db.nB = nB;
    db.nnz = nnz;
    db.nIters = iters;
    db.fStart.resize(2);
    db.fStart << 0, nF;
    db.subjectID = Eigen::VectorXi::Zero(nF);
    db.u.resize(3, nV);
    for (int i = 0; i < nV; i++) in >> db.u(0, i) >> db.u(1, i) >> db.u(2, i);
    db.v.resize(3 * nF, nV);
    for (int k = 0; k < nF; k++)
        for (int i = 0; i < nV; i++) in >> db.v(3 * k, i) >> db.v(3 * k + 1, i) >> db.v(3 * k + 2, i);
    int nT = 0;
    in >> nT;
    db.fv.resize(nT);
    for (int t = 0; t < nT; t++) {
        db.fv[t].resize(3);
        in >> db.fv[t][0] >> db.fv[t][1] >> db.fv[t][2];
    }
    if (!in) {
        std::cerr << "truncated dump\n";
        return 2;
    }

    db.compute();

    std::vector<double> err;
    err.reserve(size_t(nV) * nF);
    for (int i = 0; i < nV; i++) {
        for (int k = 0; k < nF; k++) {
            Eigen::Matrix4d mki = Eigen::Matrix4d::Zero();
            for (Eigen::SparseMatrix<double>::InnerIterator it(db.w, i); it; ++it)
                mki += it.value() * db.m.block<4, 4>(4 * k, 4 * it.row());
            Eigen::Vector3d p = mki.topLeftCorner<3, 3>() * db.u.col(i) + mki.topRightCorner<3, 1>();
            Eigen::Vector3d q = db.v.block<3, 1>(3 * k, i).cast<double>();
            err.push_back((p - q).norm());
        }
    }
    std::sort(err.begin(), err.end());
    double sum = 0;
    for (double e : err) sum += e;
    std::cout << "bones " << db.nB << "\n";
    std::cout << "rmse " << db.rmse() << "\n";
    std::cout << "mean " << sum / err.size() << "\n";
    std::cout << "p95 " << err[size_t(0.95 * (err.size() - 1))] << "\n";
    std::cout << "max " << err.back() << "\n";
    return 0;
}
