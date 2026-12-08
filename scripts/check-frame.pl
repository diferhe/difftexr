#!/usr/bin/env perl
# Checks the blue frame that difftexr draws around a changed image.
#
# With two binary PPM files, renderings of the same page without and with
# markup, it succeeds if the frame runs along every edge of the image (which
# is grey), reaches no further, and the image is where it is without markup,
# so the frame took no space.
#
# With --count-blue or --count-red and one PPM file, it prints the number of
# blue or red pixels.
use strict;
use warnings;

# Returns the width, height and pixel bytes of a binary PPM file. Dies if
# the header is not that of a binary PPM file with 8-bit channels, or if the
# number of pixel bytes does not match its size.
sub read_ppm {
    my ($path) = @_;
    open my $fh, '<:raw', $path or die "cannot read $path: $!\n";
    local $/;
    my $data = <$fh>;
    my @fields;
    while (@fields < 4) {
        $data =~ s/\A\s*(?:#[^\n]*\n\s*)*(\S+)// or die "$path is not a PPM file\n";
        push @fields, $1;
    }
    $data =~ s/\A\s// or die "$path has no space after its header\n";
    my ($magic, $width, $height, $max) = @fields;
    die "$path is not a binary PPM file with 8-bit channels\n"
        unless $magic eq 'P6' && $max eq '255';
    die "$path has no valid size\n"
        unless $width =~ /\A[1-9][0-9]*\z/ && $height =~ /\A[1-9][0-9]*\z/;
    die "$path has the wrong number of pixel bytes\n"
        unless length($data) == 3 * $width * $height;
    return ($width, $height, $data);
}

# Calls the function for each pixel, with its x, y, red, green and blue.
sub each_pixel {
    my ($width, $height, $data, $function) = @_;
    for my $y (0 .. $height - 1) {
        for my $x (0 .. $width - 1) {
            $function->($x, $y, unpack 'C3', substr($data, 3 * ($y * $width + $x), 3));
        }
    }
}

sub is_grey { my ($r, $g, $b) = @_; abs($r - 128) <= 3 && abs($g - 128) <= 3 && abs($b - 128) <= 3 }
sub is_blue { my ($r, $g, $b) = @_; $b > 150 && $r < 110 && $g < 110 }
sub is_red { my ($r, $g, $b) = @_; $r > 150 && $g < 110 && $b < 110 }

if (@ARGV == 2 && ($ARGV[0] eq '--count-blue' || $ARGV[0] eq '--count-red')) {
    my $test = $ARGV[0] eq '--count-red' ? \&is_red : \&is_blue;
    my $count = 0;
    each_pixel(read_ppm($ARGV[1]), sub { $count++ if $test->(@_[2 .. 4]) });
    print "$count\n";
    exit 0;
}
die "usage: $0 BARE.ppm FRAMED.ppm | --count-blue FILE.ppm | --count-red FILE.ppm\n" unless @ARGV == 2;
my ($bare_path, $framed_path) = @ARGV;

my @bare = read_ppm($bare_path);
my @framed = read_ppm($framed_path);
die "the two pages differ in size\n" unless $bare[0] == $framed[0] && $bare[1] == $framed[1];

# The image is the rows and columns with at least 20 pixels of its grey.
# Text has grey pixels too, at its smoothed edges, but never that many in
# one row or column.
my (%rows, %columns);
each_pixel(@bare, sub {
    my ($x, $y) = @_;
    return unless is_grey(@_[2 .. 4]);
    $rows{$y}++;
    $columns{$x}++;
});
my @ys = sort { $a <=> $b } grep { $rows{$_} >= 20 } keys %rows;
my @xs = sort { $a <=> $b } grep { $columns{$_} >= 20 } keys %columns;
die "no image found in $bare_path\n" unless @xs && @ys;
my ($left, $top, $right, $bottom) = ($xs[0], $ys[0], $xs[-1], $ys[-1]);

# For each edge, the script records the positions along it that have a blue
# pixel within 2 pixels of the edge. A frame must cover nearly all of them, so a few thick
# patches cannot stand in for a whole edge. Blue pixels further out, grey
# pixels outside the image, and a framed image without its grey inside all
# count as problems.
my %covered = map { $_ => {} } qw(left right top bottom);
my ($outside, $grey_outside, $grey_inside) = (0, 0, 0);
my $near = sub { abs($_[0] - $_[1]) <= 2 };
each_pixel(@framed, sub {
    my ($x, $y, @rgb) = @_;
    my $inside = $x >= $left - 2 && $x <= $right + 2 && $y >= $top - 2 && $y <= $bottom + 2;
    if (is_blue(@rgb)) {
        if (!$inside) {
            $outside++;
            return;
        }
        $covered{left}{$y} = 1 if $near->($x, $left);
        $covered{right}{$y} = 1 if $near->($x, $right);
        $covered{top}{$x} = 1 if $near->($y, $top);
        $covered{bottom}{$x} = 1 if $near->($y, $bottom);
    } elsif (is_grey(@rgb)) {
        if ($inside) {
            $grey_inside++;
        } else {
            $grey_outside++;
        }
    }
});

my @problems;
my $width = $right - $left + 1;
my $height = $bottom - $top + 1;
my %length = (left => $height, right => $height, top => $width, bottom => $width);
for my $side (sort keys %covered) {
    my $count = keys %{ $covered{$side} };
    push @problems, "the frame covers $count of $length{$side} pixels of the $side edge"
        if $count < 0.9 * $length{$side};
}
push @problems, "$outside blue pixels lie outside the image" if $outside;
push @problems, "the image moved" if $grey_outside > 20;
push @problems, "the framed image is missing" if $grey_inside < 0.8 * ($width - 6) * ($height - 6);
if (@problems) {
    print "image $left $top $right $bottom: ", join('; ', @problems), "\n";
    exit 1;
}
